// 作成ダイアログ（エディターを連れてくる）は、表示が落ち着いた後（idle）に先に読む。
// idle は手で進める代役で起こし、時間に依らずに縛る
import { afterEach, describe, expect, it, vi } from 'vitest';
import { ref } from 'vue';
import { createPinia } from 'pinia';
import { mount, flushPromises, enableAutoUnmount } from '@vue/test-utils';
import { QueryClient, VueQueryPlugin } from '@tanstack/vue-query';
import type { TenantUuid } from '@/lib/api-ids';

const loads = vi.hoisted(() => ({ dialog: 0 }));

// 読み込みを数える（中身は実物のまま）。静的 import ならこのファイルの import の時点で数が増える
vi.mock('@/components/tasks/CreateTaskDialog.vue', async (importOriginal) => {
  loads.dialog += 1;
  return importOriginal();
});
vi.mock('vike/client/router', () => ({ navigate: vi.fn() }));
vi.mock('@/composables/useHydrated', () => ({ useHydrated: () => ref(true) }));
/*
 * MarkdownEditor (CodeMirror) は happy-dom では起動できないため textarea の
 * 代役に差し替える (説明は stub 側)。実物は story が実ブラウザで見る。
 */
vi.mock('@/components/markdown/MarkdownEditor.vue', async () => ({
  default: (await import('@/components/markdown/__tests__/markdown-editor-stub')).default,
}));

import DashboardCreateTask from '../DashboardCreateTask.vue';

enableAutoUnmount(afterEach);
afterEach(() => {
  vi.unstubAllGlobals();
});

const tenantId = '00000000-0000-4000-8000-000000000001' as TenantUuid;
const project = {
  id: '00000000-0000-4000-8000-000000000002',
  tenant_id: tenantId,
  key: 'KOY',
  name: 'Koyori',
  description: '',
  icon_emoji: null,
  icon_url: null,
  is_personal: false,
  personal_owner_id: null,
  inherit_tenant_members: true,
};
const status = {
  id: 'todo',
  project_id: project.id,
  name: 'Todo',
  color: '#777777',
  position: 0,
  is_default: true,
  is_done_state: false,
  is_default_done: false,
  is_review_state: false,
  is_in_progress_state: false,
  created_at: '2026-09-22T00:00:00Z',
};
const json = (data: unknown) =>
  new Response(JSON.stringify(data), { headers: { 'Content-Type': 'application/json' } });
const button = (text: string) =>
  [...document.querySelectorAll('button')].find((b) => b.textContent?.trim() === text)!;
const selectDialogOpen = () =>
  [...document.querySelectorAll('dialog')].some(
    (d) => d.open && d.textContent?.includes('タスクを追加するプロジェクトを選んでください'),
  );
const titleInput = () => document.querySelector<HTMLInputElement>('input[name="title"]');

describe('DashboardCreateTask の作成ダイアログの先読み', () => {
  it('idle で読み始め、読み終えた後の「次へ」はすぐ作成の段に進む', async () => {
    const idle: (() => void)[] = [];
    vi.stubGlobal('requestIdleCallback', (cb: () => void) => idle.push(cb));
    vi.stubGlobal('cancelIdleCallback', () => {});
    vi.stubGlobal(
      'fetch',
      vi.fn(async (req: Request) => json(req.url.endsWith('/statuses') ? [status] : [])),
    );
    const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
    mount(DashboardCreateTask, {
      attachTo: document.body,
      props: { open: true, tenantId, projects: [project] },
      global: {
        plugins: [[VueQueryPlugin, { queryClient: client }], createPinia()],
        provide: { 'vike-vue:usePageContext': { routeParams: { tenant: 'acme' } } },
      },
    });
    await flushPromises();
    // idle が来るまでは読まない
    expect(loads.dialog).toBe(0);
    expect(idle).toHaveLength(1);

    idle.forEach((cb) => cb());
    await vi.dynamicImportSettled();
    await flushPromises();
    expect(loads.dialog).toBe(1);

    button('次へ').click();
    await vi.dynamicImportSettled();
    await flushPromises();
    expect(loads.dialog).toBe(1);
    expect(selectDialogOpen()).toBe(false);
    expect(document.activeElement).toBe(titleInput());
  });
});
