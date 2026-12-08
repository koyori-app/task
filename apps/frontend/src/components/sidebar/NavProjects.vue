<script setup lang="ts">
import { PhFiles, PhGear, PhGitPullRequest, PhListChecks, PhPlus } from '@phosphor-icons/vue';
import { ChartGantt } from '@lucide/vue';
import { type Component, computed, ref, watch } from 'vue';
import type { components } from '@/generated/api';

import { Accordion, Button, SidebarLink, Skeleton } from '@koyori-app/ui-vue';

import { openIdCopyMenu } from '@/composables/useIdCopyMenu';

type ProjectNavItem = components['schemas']['ProjectResponse'];

const props = defineProps<{
  tenantSlug: string;
  projects: components['schemas']['ProjectResponse'][];
  /** 現在の URL パス。active 強調と展開の判定に使う */
  currentPath?: string;
  loading?: boolean;
  error?: boolean;
  /** ガントの口を出すか（テナントのガントと同じく、実験的な機能の設定で出す） */
  showGantt?: boolean;
  /** 共有プロジェクトを作れる人（テナントのオーナーと Admin）にだけ、作成ボタンを出す。既定は出さない */
  canCreate?: boolean;
}>();

const emit = defineEmits<{
  retry: [];
  create: [];
}>();

const sortedProjects = computed(() =>
  [...props.projects].sort((a, b) => {
    if (a.is_personal === b.is_personal) return a.name.localeCompare(b.name);
    return a.is_personal ? -1 : 1;
  }),
);

/** 開発者モードのとき、見出しの右クリックで ID のコピーを出す。中のリンクは標準のメニューを残す */
function onProjectMenu(event: MouseEvent, project: ProjectNavItem) {
  if ((event.target as Element).closest('a[href]')) return;
  openIdCopyMenu(event, { kind: 'project', id: project.id, name: project.name });
}

function projectBaseUrl(project: ProjectNavItem) {
  return `/${props.tenantSlug}/projects/${project.key}`;
}

/** プロジェクト配下のページを開いているか（初期展開・親の active 判定） */
function isProjectActive(project: ProjectNavItem) {
  return !!props.currentPath && props.currentPath.startsWith(`${projectBaseUrl(project)}/`);
}

/**
 * 開いているプロジェクト。サイドバーはクライアント遷移で作り直されないので、`defaultOpen`
 * （マウント時に 1 回だけ読まれる）ではなくこちらで持ち、現在の URL に追従させる
 */
const openIds = ref<Set<string>>(new Set());

function setOpen(id: string, open: boolean) {
  const next = new Set(openIds.value);
  if (open) next.add(id);
  else next.delete(id);
  openIds.value = next;
}

// 別のプロジェクトへ移ったらそのプロジェクトを開く。見るのはプロジェクトの切り替わりだけで、
// 同じプロジェクトの中を移っても手で畳んだものは開き直さない。他のプロジェクトは閉じない
const activeProjectId = computed(() => sortedProjects.value.find(isProjectActive)?.id ?? null);
watch(
  activeProjectId,
  (id) => {
    if (id) setOpen(id, true);
  },
  { immediate: true },
);

interface ProjectChild {
  label: string;
  href: string;
  icon: Component;
}

function projectChildren(project: ProjectNavItem): ProjectChild[] {
  const base = projectBaseUrl(project);
  const children: ProjectChild[] = [
    { label: 'タスク', href: `${base}/tasks`, icon: PhListChecks },
    // ガントはタスクの別の見え方なので、タスクの次に置く。
    // 予定の API は個人プロジェクトを返さないので、個人プロジェクトには出さない
    ...(props.showGantt && !project.is_personal
      ? [{ label: 'ガントチャート', href: `${base}/gantt`, icon: ChartGantt }]
      : []),
    { label: 'ドキュメント', href: `${base}/docs`, icon: PhFiles },
  ];
  // 個人プロジェクト（個人 Inbox）はシステム管理のため設定を出さない。
  // レビューも、設定へ入れない＝GitHub 連携を張る手段が無いので出さない
  if (!project.is_personal) {
    children.push({ label: 'レビュー', href: `${base}/reviews`, icon: PhGitPullRequest });
    children.push({ label: '設定', href: `${base}/settings`, icon: PhGear });
  }
  return children;
}

/** アイコンの無いプロジェクトに丸で出す頭文字（サロゲートペアを割らない） */
function projectInitial(project: ProjectNavItem) {
  return ([...project.name.trim()][0] ?? '?').toUpperCase();
}

function isChildActive(child: ProjectChild) {
  // 完全一致 or セグメント境界付き前方一致（tasks と tasks-archive のような
  // 接頭辞衝突を防ぎつつ、配下ページ /…/tasks/T-1 でも「タスク」を active に保つ）
  return (
    !!props.currentPath &&
    (props.currentPath === child.href || props.currentPath.startsWith(`${child.href}/`))
  );
}
</script>

<template>
  <div class="flex flex-col gap-(--koyori-space-xs)">
    <div
      class="flex items-center justify-between gap-2 px-3 in-data-[sidebar-rail=true]:justify-center in-data-[sidebar-rail=true]:px-0"
    >
      <!-- レールでは見出しの文字が幅に収まらないので、読み上げにだけ残す -->
      <h2 class="text-xs font-medium text-muted-foreground in-data-[sidebar-rail=true]:sr-only">
        Projects
      </h2>
      <Button
        v-if="tenantSlug && canCreate"
        variant="ghost"
        ariaLabel="プロジェクトを作成"
        @click="emit('create')"
      >
        <template #icon><PhPlus class="size-4" /></template>
      </Button>
    </div>
    <div v-if="loading" class="flex flex-col gap-(--koyori-space-xs)">
      <p class="sr-only">プロジェクトを読み込み中…</p>
      <Skeleton v-for="n in 3" :key="n" />
    </div>
    <!-- レールでは文言とボタンが幅に収まらないので、失敗・0 件の案内は広げたときに出す -->
    <div v-else-if="error" class="flex flex-col gap-2 px-3 py-2 in-data-[sidebar-rail=true]:hidden">
      <p class="text-xs leading-snug text-destructive">プロジェクト一覧を取得できませんでした</p>
      <Button variant="tertiary" label="再試行" @click="emit('retry')" />
    </div>
    <div v-else-if="sortedProjects.length === 0" class="p-2 in-data-[sidebar-rail=true]:hidden">
      <div class="rounded-lg border border-dashed px-3 py-3.5 text-center">
        <p class="mb-2.5 text-xs leading-snug text-muted-foreground">
          プロジェクトはまだありません。
        </p>
        <Button
          v-if="tenantSlug && canCreate"
          class="w-full"
          label="プロジェクトを作成"
          @click="emit('create')"
        >
          <template #icon><PhPlus class="size-3.5" /></template>
        </Button>
      </div>
    </div>
    <template v-else>
      <!-- レールではアイコンだけが縦に並び、どれがプロジェクトの中の項目か分からないので、
           開いているプロジェクトは見出しと中の項目を角丸の帯で囲む -->
      <div
        v-for="project in sortedProjects"
        :key="project.id"
        data-project-group
        @contextmenu="onProjectMenu($event, project)"
        class="rounded-xl border border-transparent in-data-[sidebar-rail=true]:has-[[aria-expanded=true]]:border-border in-data-[sidebar-rail=true]:has-[[aria-expanded=true]]:bg-sidebar-accent/50 in-data-[sidebar-rail=true]:has-[[aria-expanded=true]]:-mx-1 in-data-[sidebar-rail=true]:has-[[aria-expanded=true]]:p-1"
      >
        <Accordion
          :id="project.id"
          :label="project.name"
          :open="openIds.has(project.id)"
          :on-open-change="(open: boolean) => setOpen(project.id, open)"
        >
          <template #icon>
            <img
              v-if="project.icon_url"
              :src="project.icon_url"
              alt=""
              class="size-4 shrink-0 rounded-sm object-cover"
            />
            <span v-else-if="project.icon_emoji" class="text-base leading-none">{{
              project.icon_emoji
            }}</span>
            <span
              v-else
              class="flex size-4 shrink-0 items-center justify-center rounded-full bg-accent text-[10px] font-semibold leading-none"
              >{{ projectInitial(project) }}</span
            >
          </template>
          <div v-if="tenantSlug" class="flex flex-col gap-(--koyori-space-xs)">
            <SidebarLink
              v-for="child in projectChildren(project)"
              :key="child.href"
              :label="child.label"
              :href="child.href"
              :current="isChildActive(child)"
            >
              <template #icon><component :is="child.icon" class="size-4" /></template>
            </SidebarLink>
          </div>
        </Accordion>
      </div>
    </template>
  </div>
</template>
