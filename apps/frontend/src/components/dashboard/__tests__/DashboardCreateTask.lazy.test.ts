// 作成ダイアログ（エディターを連れてくる）は idle で先に読む。このファイルは idle が来る前に「次へ」を押した時を見る:
// 読み終わるまで選ぶ段のダイアログを残し（何も出ない間を作らない）、実物のダイアログで
// 初回に開いた直後のフォーカス・入力・閉じてからの開き直しを確かめる。idle で読む方は .prefetch.test.ts
import { afterEach, describe, expect, it, vi } from 'vitest';
import { nextTick, ref } from 'vue';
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

async function goNext() {
  button('次へ').click();
  // 動的 import の解決を待つ（時間ではなく読み込みの終わりで待つ）
  await vi.dynamicImportSettled();
  await flushPromises();
}

describe('DashboardCreateTask の作成ダイアログの読み込み（idle の前に押す）', () => {
  it('読み終わるまで選ぶ段を残し、初回に開いた直後からタイトルに入力でき、開き直しても同じ', async () => {
    // idle が来ない環境にする（先読みは走らない）
    vi.stubGlobal('requestIdleCallback', () => 1);
    vi.stubGlobal('cancelIdleCallback', () => {});
    vi.stubGlobal(
      'fetch',
      vi.fn(async (req: Request) => json(req.url.endsWith('/statuses') ? [status] : [])),
    );
    const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
    const wrapper = mount(DashboardCreateTask, {
      attachTo: document.body,
      props: { open: true, tenantId, projects: [project] },
      global: {
        plugins: [[VueQueryPlugin, { queryClient: client }], createPinia()],
        provide: { 'vike-vue:usePageContext': { routeParams: { tenant: 'acme' } } },
      },
    });
    await flushPromises();
    // idle の前なのでまだ読んでいない
    expect(loads.dialog).toBe(0);
    expect(titleInput()).toBeNull();
    expect(selectDialogOpen()).toBe(true);

    // 押した直後（読み込みの最中）も選ぶ段のダイアログは開いたまま
    button('次へ').click();
    await nextTick();
    expect(titleInput()).toBeNull();
    expect(selectDialogOpen()).toBe(true);
    await vi.dynamicImportSettled();
    await flushPromises();
    expect(selectDialogOpen()).toBe(false);
    expect(loads.dialog).toBe(1);
    const first = titleInput();
    expect(first).not.toBeNull();
    expect(document.activeElement).toBe(first);
    first!.value = '初回の入力';
    first!.dispatchEvent(new Event('input'));
    await flushPromises();
    expect(titleInput()!.value).toBe('初回の入力');

    // 閉じて開き直す: 読み込みは一度きりで、また初めからタイトルに入力できる
    await wrapper.setProps({ open: false });
    await flushPromises();
    expect(titleInput()).toBeNull();
    await wrapper.setProps({ open: true });
    await flushPromises();
    await goNext();
    expect(loads.dialog).toBe(1);
    const again = titleInput();
    expect(again).not.toBeNull();
    expect(document.activeElement).toBe(again);
    expect(again!.value).toBe('');
    again!.value = '二度目の入力';
    again!.dispatchEvent(new Event('input'));
    await flushPromises();
    expect(titleInput()!.value).toBe('二度目の入力');
  });
});
