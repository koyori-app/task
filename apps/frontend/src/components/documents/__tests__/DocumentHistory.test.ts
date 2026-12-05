import { QueryClient, VueQueryPlugin } from '@tanstack/vue-query';
import { enableAutoUnmount, flushPromises, mount } from '@vue/test-utils';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

import type { TenantUuid } from '@/lib/api-ids';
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

function mountHistory(canRestore = true) {
  return mount(DocumentHistory, {
    props: {
      tenantId: 'tenant-1' as TenantUuid,
      fileId: 'file-1',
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
});
