<script setup lang="ts">
import { GitBranch, X } from '@lucide/vue';
import { useQueryClient } from '@tanstack/vue-query';
import { computed, ref, watch } from 'vue';

import { Button, HoverCard } from '@koyori-app/ui-vue';
import ForgeBranchCard from '@/components/tasks/ForgeBranchCard.vue';
import { useOperationStates } from '@/composables/useOperationStates';
import { forgeOperationScope } from '@/composables/useTaskForge';
import type { components } from '@/generated/api';
import { fetchClient } from '@/lib/api-vue-query';
import { httpUrl } from '@/lib/task-activity';

/**
 * リポジトリ欄の「ブランチ」タブの中身（docs/dev/features/tasks/github-tasks/index.md の「画面」）。
 * ブランチ名の `KEY-N` で結ばれたブランチを並べ、リンクを外せる。見出しはタブが持つ。
 */
const FORGE_PATH = '/v1/tenants/{tenant_id}/projects/{project_id}/tasks/{id}/forge' as const;
const BRANCH_PATH =
  '/v1/tenants/{tenant_id}/projects/{project_id}/tasks/{id}/forge/branches/{link_id}' as const;

const props = defineProps<{
  tenantId: string;
  projectId: string;
  taskId: string;
  branches: components['schemas']['TaskForgeBranch'][];
}>();

const queryClient = useQueryClient();
const operations = useOperationStates();
const errorMessage = ref<string | null>(null);

const scope = computed(() => forgeOperationScope(props.tenantId, props.projectId, props.taskId));
// PR の解除の `unlink/` とは前方一致しない名前にする（離れたときにまとめて消されない）
const unlinkKey = (linkId: string) => `${scope.value}branch-unlink/${linkId}/`;
const removing = (linkId: string) => operations.state(unlinkKey(linkId))?.status === 'pending';

// 別のタスクへ移っても同じインスタンス。移る前に送った解除の失敗を移った先に出さない
let viewGeneration = 0;
watch(scope, () => {
  viewGeneration += 1;
  errorMessage.value = null;
});

async function unlink(linkId: string) {
  // 同じタスクの中では 1 件ずつ。別のタスクの応答待ちでは止めない
  if (props.branches.some((branch) => removing(branch.id))) return;
  const generation = viewGeneration;
  const { tenantId, projectId, taskId } = props;
  await operations.run(unlinkKey(linkId), async () => {
    errorMessage.value = null;
    try {
      const { error, response } = await fetchClient.DELETE(BRANCH_PATH, {
        params: {
          path: { tenant_id: tenantId, project_id: projectId, id: taskId, link_id: linkId },
        },
      });
      if (error) {
        throw new Error(
          response.status === 403
            ? 'ブランチのリンクを外す権限がありません'
            : 'ブランチのリンクを外せませんでした',
        );
      }
      await queryClient.invalidateQueries({
        queryKey: ['get', FORGE_PATH, { tenantId, projectId, taskId }],
      });
    } catch (error) {
      if (generation !== viewGeneration) return;
      errorMessage.value =
        error instanceof Error ? error.message : 'ブランチのリンクを外せませんでした';
    }
  });
}
</script>

<template>
  <div>
    <ul class="divide-y divide-border/60">
      <li
        v-for="branch in branches"
        :key="branch.id"
        class="flex min-h-12 items-center gap-2 py-1.5 text-sm"
        data-forge-branch
      >
        <GitBranch class="size-4 shrink-0 text-muted-foreground" aria-hidden="true" />
        <HoverCard :label="`${branch.branch} のブランチ`">
          <span class="min-w-0 flex-1">
            <a
              v-if="httpUrl(branch.html_url)"
              :href="httpUrl(branch.html_url)!"
              target="_blank"
              rel="noopener noreferrer"
              class="block truncate font-mono text-xs font-medium hover:underline"
              >{{ branch.branch }}</a
            >
            <span v-else class="block truncate font-mono text-xs font-medium">{{
              branch.branch
            }}</span>
          </span>
          <template #content><ForgeBranchCard :branch="branch" /></template>
        </HoverCard>
        <Button
          type="button"
          variant="ghost"
          class="ml-auto shrink-0"
          :ariaLabel="`${branch.branch} のリンクを外す`"
          :disabled="removing(branch.id)"
          @click="unlink(branch.id)"
        >
          <template #icon><X class="size-4" aria-hidden="true" /></template>
        </Button>
      </li>
    </ul>
    <p v-if="errorMessage" class="mt-1 text-sm text-destructive" role="alert">{{ errorMessage }}</p>
  </div>
</template>
