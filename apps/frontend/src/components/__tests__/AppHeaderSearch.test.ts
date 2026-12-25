import { afterEach, describe, expect, it, vi } from 'vitest';
import { flushPromises, mount } from '@vue/test-utils';
import { QueryClient, VueQueryPlugin } from '@tanstack/vue-query';

const { GET, projects } = vi.hoisted(() => ({
  GET: vi.fn(),
  projects: [] as { id: string; key: string; name: string }[],
}));

vi.mock('vike/client/router', () => ({ navigate: vi.fn() }));
vi.mock('@/stores/tenant', () => ({
  useTenantStore: () => ({ selectedTenant: { id: 'tenant-1', display_id: 'acme' } }),
}));
vi.mock('@/lib/api-vue-query', () => ({
  fetchClient: { GET },
  useProjectsQuery: () => ({ data: { value: projects } }),
}));

import AppHeaderSearch from '../AppHeaderSearch.vue';

function setProjects(count: number) {
  projects.splice(
    0,
    projects.length,
    ...Array.from({ length: count }, (_, i) => ({
      id: `p-${i + 1}`,
      key: `P${i + 1}`,
      name: `Project ${i + 1}`,
    })),
  );
}

function mountSearch() {
  const queryClient = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  return mount(AppHeaderSearch, {
    global: { plugins: [[VueQueryPlugin, { queryClient }]] },
  });
}

async function searchFor(wrapper: ReturnType<typeof mountSearch>, text: string) {
  await wrapper.find('input').setValue(text);
  await vi.advanceTimersByTimeAsync(250);
  await flushPromises();
}

describe('AppHeaderSearch', () => {
  afterEach(() => {
    vi.useRealTimers();
    GET.mockReset();
  });

  it('9 個目以降のプロジェクトも検索する', async () => {
    vi.useFakeTimers();
    setProjects(9);
    GET.mockImplementation(async (_path, { params }) => ({
      data: {
        tasks:
          params.path.project_id === 'p-9'
            ? [{ id: 't-1', seq_id: 7, title: '深いプロジェクトのタスク' }]
            : [],
      },
    }));

    const wrapper = mountSearch();
    await searchFor(wrapper, 'タスク');

    expect(GET).toHaveBeenCalledTimes(9);
    expect(wrapper.text()).toContain('深いプロジェクトのタスク');
  });

  it('一部のプロジェクトの検索が失敗したら一覧の案内で知らせる', async () => {
    vi.useFakeTimers();
    setProjects(2);
    GET.mockImplementation(async (_path, { params }) => {
      if (params.path.project_id === 'p-1') return { error: { message: 'boom' } };
      return { data: { tasks: [{ id: 't-1', seq_id: 7, title: '見つかったタスク' }] } };
    });

    const wrapper = mountSearch();
    await searchFor(wrapper, 'タスク');

    expect(wrapper.text()).toContain('見つかったタスク');
    expect(wrapper.text()).toContain('一部のプロジェクトを検索できませんでした');
  });

  it('失敗した検索は同じ語を打ち直すと再検索する', async () => {
    vi.useFakeTimers();
    setProjects(1);
    GET.mockImplementationOnce(async () => ({ error: { message: 'boom' } }));
    const wrapper = mountSearch();
    await searchFor(wrapper, 'タスク');
    expect(GET).toHaveBeenCalledTimes(1);
    expect(wrapper.text()).toContain('検索に失敗しました。もう一度お試しください');

    GET.mockImplementation(async () => ({
      data: { tasks: [{ id: 't-1', seq_id: 7, title: '回復後のタスク' }] },
    }));
    await searchFor(wrapper, '');
    await searchFor(wrapper, 'タスク');

    expect(GET).toHaveBeenCalledTimes(2);
    expect(wrapper.text()).toContain('回復後のタスク');
  });

  const words = (prefix: string, count: number) =>
    Array.from({ length: count }, (_, i) => `${prefix}${i}`).join(' ');

  it.each([
    ['文字数', '😀'.repeat(255), '😀'.repeat(256), '検索語は 255 文字以内で入力してください'],
    ['語数', words('w', 30), words('w', 31), '検索語は 30 語以内で入力してください'],
    [
      '@名 の数',
      `${words('@u', 10)} @`,
      words('@u', 11),
      '検索語の @名 は 10 語以内で入力してください',
    ],
  ])('%sが上限を超えた検索語は送らずに理由を出す', async (_name, accepted, rejected, message) => {
    vi.useFakeTimers();
    setProjects(1);
    GET.mockImplementation(async () => ({ data: { tasks: [] } }));

    const wrapper = mountSearch();
    await searchFor(wrapper, rejected);
    expect(GET).not.toHaveBeenCalled();
    expect(wrapper.text()).toContain(message);

    await searchFor(wrapper, accepted);
    expect(GET).toHaveBeenCalledTimes(1);
    expect(wrapper.text()).not.toContain(message);
  });

  it('すべての検索が失敗したら失敗の案内を出す', async () => {
    vi.useFakeTimers();
    setProjects(2);
    GET.mockImplementation(async () => ({ error: { message: 'boom' } }));

    const wrapper = mountSearch();
    await searchFor(wrapper, 'タスク');

    expect(wrapper.text()).toContain('検索に失敗しました。もう一度お試しください');
  });
});
