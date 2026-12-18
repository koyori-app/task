import { QueryClient, VueQueryPlugin } from '@tanstack/vue-query';
import { enableAutoUnmount, flushPromises, mount } from '@vue/test-utils';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

import type { TenantUuid } from '@/lib/api-ids';
import { driveFileRevisionQueryOptions } from '@/lib/api-vue-query';
import DocumentHistory from '../DocumentHistory.vue';

enableAutoUnmount(afterEach);

const editor = { id: 'u1', username: 'hanako' };
const REVISIONS = [
  {
    id: 'r2',
    created_at: '2026-12-02T00:00:00Z',
    updated_at: '2026-12-02T01:00:00Z',
    editors: [editor],
    size: 30,
  },
  {
    id: 'r1',
    created_at: '2026-12-01T00:00:00Z',
    updated_at: '2026-12-01T00:00:00Z',
    editors: [],
    size: 20,
  },
];
const BODIES: Record<string, string> = { r2: '今日は雨です\n', r1: '今日は晴れです\n' };

beforeEach(() => {
  vi.stubGlobal('fetch', async (input: Request) => {
    const path = new URL(input.url).pathname;
    if (path.endsWith('/drive/files/file-1/revisions'))
      return Response.json({ revisions: REVISIONS });
    const id = path.match(/\/revisions\/(\w+)$/)?.[1];
    if (id && BODIES[id]) {
      const revision = REVISIONS.find((r) => r.id === id)!;
      return Response.json({ ...revision, body: BODIES[id] });
    }
    return Response.json({ message: 'not found' }, { status: 404 });
  });
});

afterEach(() => {
  vi.unstubAllGlobals();
});

type Row = { id: string; at: string; by: string; canDelete?: boolean };
const ROWS: Row[] = [
  { id: 'r2', at: '2026-12-02T01:00:00Z', by: 'hanako' },
  { id: 'r1', at: '2026-12-01T00:00:00Z', by: '' },
];

function mountHistory(canRestore = true, revisions: Row[] = ROWS) {
  return mount(DocumentHistory, {
    props: {
      revisions,
      listError: false,
      revisionOptions: (id: string) =>
        driveFileRevisionQueryOptions('tenant-1' as TenantUuid, 'file-1', id),
      current: '今日は雨です\n\n追記\n',
      canRestore,
    },
    global: { plugins: [[VueQueryPlugin, { queryClient: new QueryClient() }]] },
    attachTo: document.body,
  });
}

const viewer = (wrapper: ReturnType<typeof mountHistory>) =>
  wrapper.element.querySelector('[data-revision-view]')!;

describe('DocumentHistory', () => {
  it('版の一覧を出し、「現在」は最新の版との差分を出す', async () => {
    const wrapper = mountHistory();
    await flushPromises();
    const options = wrapper.findAll('nav button').map((o) => o.text());
    expect(options[0]).toBe('現在');
    expect(options).toHaveLength(3);
    expect(options[1]).toContain('hanako');
    await flushPromises();
    expect(viewer(wrapper).textContent).toContain('追記');
    expect(viewer(wrapper).querySelector('.doc-diff-added')?.textContent).toContain('追記');
    // 「現在」には戻す操作が無い
    expect(wrapper.text()).not.toContain('この版に戻す');
  });

  it('版を選ぶと本文と 1 つ前の版との差分を出し、「この版に戻す」で restore を出す', async () => {
    const wrapper = mountHistory();
    await flushPromises();
    await wrapper.findAll('[data-revision]')[0]!.trigger('click');
    await flushPromises();
    expect(viewer(wrapper).querySelector('.doc-diff-added')?.textContent).toBe('雨');
    expect(viewer(wrapper).querySelector('.doc-diff-removed')?.textContent).toBe('晴れ');

    const restore = wrapper.findAll('button').find((b) => b.text() === 'この版に戻す')!;
    await restore.trigger('click');
    expect(wrapper.emitted('restore')).toEqual([['今日は雨です\n']]);
  });

  it('いちばん古い版は差分を出さない', async () => {
    const wrapper = mountHistory();
    await flushPromises();
    await wrapper.findAll('[data-revision]')[1]!.trigger('click');
    await flushPromises();
    expect(viewer(wrapper).textContent).toContain('今日は晴れです');
    expect(viewer(wrapper).querySelector('.doc-diff-added, .doc-diff-removed')).toBeNull();
  });

  it('読むだけの人には「この版に戻す」を出さない', async () => {
    const wrapper = mountHistory(false);
    await flushPromises();
    await wrapper.findAll('[data-revision]')[0]!.trigger('click');
    await flushPromises();
    expect(viewer(wrapper).querySelector('.doc-diff-added')?.textContent).toBe('雨');
    expect(wrapper.text()).not.toContain('この版に戻す');
  });

  it('書いた人の無い版は名前の行を出さない', async () => {
    const wrapper = mountHistory();
    await flushPromises();
    const rows = wrapper.findAll('[data-revision]');
    expect(rows[0]!.findAll('span')).toHaveLength(1);
    expect(rows[1]!.findAll('span')).toHaveLength(0);
  });

  it('canDelete の行にだけ削除ボタンを出し、押すと版を選ばずに delete を出す', async () => {
    const wrapper = mountHistory(true, [
      { ...ROWS[0]!, canDelete: false },
      { ...ROWS[1]!, canDelete: true },
    ]);
    await flushPromises();
    const buttons = wrapper.findAll('[data-revision-delete]');
    expect(buttons).toHaveLength(1);
    expect(buttons[0]!.attributes('aria-label')).toBe('この版を削除');
    await buttons[0]!.trigger('click');
    expect(wrapper.emitted('delete')).toEqual([['r1']]);
    expect(wrapper.findAll('[data-revision]')[1]!.attributes('aria-current')).toBeUndefined();
  });

  it('canDelete を渡さなければ削除ボタンを出さない（ドキュメントの表示は変わらない）', async () => {
    const wrapper = mountHistory();
    await flushPromises();
    expect(wrapper.find('[data-revision-delete]').exists()).toBe(false);
  });

  it('選んでいた版が一覧から消えたら「現在」に戻す', async () => {
    const wrapper = mountHistory();
    await flushPromises();
    await wrapper.findAll('[data-revision]')[1]!.trigger('click');
    await wrapper.setProps({ revisions: [ROWS[0]!] });
    const current = wrapper.findAll('nav button')[0]!;
    expect(current.attributes('aria-current')).toBe('true');
  });
});
