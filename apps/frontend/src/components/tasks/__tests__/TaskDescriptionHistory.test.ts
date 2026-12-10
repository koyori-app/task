import { ConfirmDialog } from '@koyori-app/ui-vue';
import { QueryClient, VueQueryPlugin } from '@tanstack/vue-query';
import { enableAutoUnmount, flushPromises, mount } from '@vue/test-utils';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { nextTick } from 'vue';

import type { ProjectUuid, TenantUuid } from '@/lib/api-ids';
import TaskDescriptionHistory from '../TaskDescriptionHistory.vue';

enableAutoUnmount(afterEach);

const LIST_PATH = '/tasks/ENG-1/description-revisions';
let revisions: Array<Record<string, unknown>>;
let listCalls: number;
let deleteCalls: string[];
let deleteResponse: () => Response;
let listFails: boolean;

const BODIES: Record<string, string> = { r3: '今の本文\n', r2: '前の本文\n', r1: '' };

beforeEach(() => {
  revisions = [
    {
      id: 'r3',
      created_at: '2026-12-03T00:00:00Z',
      editor: { id: 'u1', username: 'hanako' },
      can_delete: false,
    },
    {
      id: 'r2',
      created_at: '2026-12-02T00:00:00Z',
      editor: { id: 'u2', username: 'taro' },
      can_delete: true,
    },
    { id: 'r1', created_at: '2026-12-01T00:00:00Z', editor: null, can_delete: false },
  ];
  listCalls = 0;
  deleteCalls = [];
  listFails = false;
  deleteResponse = () => new Response(null, { status: 204 });
  vi.stubGlobal('fetch', async (input: Request) => {
    const path = new URL(input.url).pathname;
    if (path.endsWith(LIST_PATH)) {
      listCalls += 1;
      if (listFails) return Response.json({ message: 'boom' }, { status: 500 });
      return Response.json({ revisions });
    }
    const id = path.match(/\/description-revisions\/(\w+)$/)?.[1];
    if (id && input.method === 'DELETE') {
      deleteCalls.push(id);
      return deleteResponse();
    }
    if (id && id in BODIES) {
      const revision = revisions.find((r) => r.id === id)!;
      return Response.json({ ...revision, body: BODIES[id] });
    }
    return Response.json({ message: 'not found' }, { status: 404 });
  });
});

afterEach(() => {
  vi.unstubAllGlobals();
});

function mountHistory(open = true) {
  return mount(TaskDescriptionHistory, {
    props: {
      open,
      tenantId: 'tenant-1' as TenantUuid,
      projectId: 'project-1' as ProjectUuid,
      taskId: 'ENG-1',
      current: '今の本文\n',
    },
    global: {
      plugins: [
        [
          VueQueryPlugin,
          { queryClient: new QueryClient({ defaultOptions: { queries: { retry: false } } }) },
        ],
      ],
    },
    attachTo: document.body,
  });
}

async function loaded(wrapper: ReturnType<typeof mountHistory>) {
  // 履歴の表示は遅延読み込み（defineAsyncComponent）。読み込みの初回は 1 秒を越えうる
  // （pre-commit の hook の中では vi.waitFor の既定の 1 秒に収まらなかった）ので、時間で待たず、
  // 同じ module の読み込みが済むのを待ってから、偽の fetch の応答と描画を流す
  await import('@/components/documents/DocumentHistory.vue');
  await flushPromises();
  expect(wrapper.find('[data-revision]').exists()).toBe(true);
}

const confirmDialog = (wrapper: ReturnType<typeof mountHistory>) =>
  wrapper.findComponent(ConfirmDialog);

describe('TaskDescriptionHistory', () => {
  it('閉じている間は一覧を取らず、開くと取る', async () => {
    const wrapper = mountHistory(false);
    await flushPromises();
    expect(listCalls).toBe(0);
    await wrapper.setProps({ open: true });
    await loaded(wrapper);
    expect(listCalls).toBe(1);
  });

  it('書いた人の無い版は時刻だけを出す', async () => {
    const wrapper = mountHistory();
    await loaded(wrapper);
    const rows = wrapper.findAll('[data-revision]');
    expect(rows).toHaveLength(3);
    expect(rows[0]!.text()).toContain('hanako');
    expect(rows[2]!.findAll('span')).toHaveLength(0);
  });

  it('「この版に戻す」で版の本文を restore に渡す', async () => {
    const wrapper = mountHistory();
    await loaded(wrapper);
    await wrapper.findAll('[data-revision]')[1]!.trigger('click');
    await vi.waitFor(() => {
      const restore = wrapper.findAll('button').find((b) => b.text() === 'この版に戻す');
      if (!restore || restore.attributes('disabled') !== undefined) throw new Error('not ready');
    });
    await wrapper
      .findAll('button')
      .find((b) => b.text() === 'この版に戻す')!
      .trigger('click');
    expect(wrapper.emitted('restore')).toEqual([['前の本文\n']]);
  });

  it('一覧を取れなければその旨を出す', async () => {
    listFails = true;
    const wrapper = mountHistory();
    await vi.waitFor(() => {
      if (!wrapper.text().includes('履歴を読み込めませんでした')) throw new Error('not yet');
    });
  });

  it('can_delete の行にだけ削除ボタンを出し、確認して消すと一覧を取り直す', async () => {
    const wrapper = mountHistory();
    await loaded(wrapper);
    const buttons = wrapper.findAll('[data-revision-delete]');
    expect(buttons).toHaveLength(1);
    await buttons[0]!.trigger('click');
    expect(confirmDialog(wrapper).props('open')).toBe(true);
    expect(confirmDialog(wrapper).props('confirmLabel')).toBe('削除する');
    expect(deleteCalls).toEqual([]);

    revisions = revisions.filter((r) => r.id !== 'r2');
    (confirmDialog(wrapper).props('onConfirm') as () => Promise<void>)();
    await flushPromises();
    expect(deleteCalls).toEqual(['r2']);
    expect(listCalls).toBe(2);
    expect(wrapper.findAll('[data-revision]')).toHaveLength(2);
    expect(confirmDialog(wrapper).props('open')).toBe(false);
    // 確認を閉じた後のフォーカスは履歴のダイアログの中
    await nextTick();
    expect(wrapper.get('[tabindex="-1"]').element.contains(document.activeElement)).toBe(true);
  });

  it('取り消すと DELETE を送らない', async () => {
    const wrapper = mountHistory();
    await loaded(wrapper);
    await wrapper.get('[data-revision-delete]').trigger('click');
    (confirmDialog(wrapper).props('onCancel') as () => Promise<void>)();
    await flushPromises();
    expect(confirmDialog(wrapper).props('open')).toBe(false);
    expect(deleteCalls).toEqual([]);
    expect(listCalls).toBe(1);
    expect(wrapper.get('[tabindex="-1"]').element.contains(document.activeElement)).toBe(true);
  });

  it('409 は応答のメッセージを出し、一覧は変えない', async () => {
    deleteResponse = () =>
      Response.json({ message: '現在の説明と同じ最新の版は削除できません' }, { status: 409 });
    const wrapper = mountHistory();
    await loaded(wrapper);
    await wrapper.get('[data-revision-delete]').trigger('click');
    (confirmDialog(wrapper).props('onConfirm') as () => Promise<void>)();
    await flushPromises();
    expect(deleteCalls).toEqual(['r2']);
    expect(wrapper.get('[role="alert"]').text()).toBe('現在の説明と同じ最新の版は削除できません');
    expect(listCalls).toBe(1);
    expect(wrapper.findAll('[data-revision]')).toHaveLength(3);
  });
});
