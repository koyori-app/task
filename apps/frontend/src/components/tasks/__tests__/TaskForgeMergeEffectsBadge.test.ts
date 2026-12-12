// 受け入れ条件（docs/dev/features/tasks/github-tasks/index.md から移した。テストの無い条件はページの「未実装と既知の制限」に残す）
// - 未適用表示: `state = merged` かつ `merge_effects_processed_at = NULL` の PR に「マージ済み（自動完了は未適用）」が表示され、ダイアログで再配送の依頼を案内する
// - 確認済み操作: 確認ダイアログを経て PR 行のプロジェクトのエンドポイントへ送る。処理済みの PR には出さない

import { afterEach, describe, expect, it, vi } from 'vitest';
import { enableAutoUnmount, flushPromises, mount } from '@vue/test-utils';
import { QueryClient, VueQueryPlugin } from '@tanstack/vue-query';

import type { components } from '@/generated/api';

import TaskForgeMergeEffectsBadge from '../TaskForgeMergeEffectsBadge.vue';

type PullRequest = components['schemas']['TaskForgePullRequest'];

enableAutoUnmount(afterEach);
afterEach(() => {
  vi.unstubAllGlobals();
});

const pullRequest = {
  id: 'pr-1',
  // タスクのプロジェクトとは別の、PR 行の持ち主
  project_id: 'pr-project',
  host: 'github',
  host_url: 'https://github.com',
  repo_owner: 'acme',
  repo_name: 'backend',
  number: 87,
  title: 'feat: OAuth 対応 TASK-1',
  author_handle: 'yupix',
  state: 'merged' as PullRequest['state'],
  html_url: 'https://github.com/acme/backend/pull/87',
  merged_at: '2026-10-01T00:00:00Z',
  merge_effects_processed_at: null as string | null,
  commits_complete: false,
  sources: ['body'] as PullRequest['sources'],
  closes: true,
  role: 'implementation' as PullRequest['role'],
  head_branch: null,
  unresolved: null,
};

function mountBadge(overrides: Partial<typeof pullRequest> = {}, status = 200) {
  const requests: Request[] = [];
  vi.stubGlobal('fetch', async (request: Request) => {
    requests.push(request);
    return status === 200
      ? new Response(null, { status })
      : Response.json({ message: 'conflict' }, { status });
  });
  const queryClient = new QueryClient();
  const invalidate = vi.spyOn(queryClient, 'invalidateQueries');
  const wrapper = mount(TaskForgeMergeEffectsBadge, {
    props: { tenantId: 'tenant-1', pullRequest: { ...pullRequest, ...overrides } },
    global: { plugins: [[VueQueryPlugin, { queryClient }]] },
    attachTo: document.body,
  });
  return { wrapper, requests, invalidate };
}

function button(name: string): HTMLButtonElement {
  const found = [...document.body.querySelectorAll('button')].find(
    (b) => b.textContent?.trim() === name,
  );
  if (!found) throw new Error(`button not found: ${name}`);
  return found;
}

/** 開いているダイアログ。閉じたダイアログも DOM に残るので open で絞る */
function openDialog() {
  return document.body.querySelector('dialog[open]');
}

describe('TaskForgeMergeEffectsBadge', () => {
  it.each([
    ['処理済み', { merge_effects_processed_at: '2026-10-01T00:10:00Z' }],
    [
      'マージされていない',
      { state: 'open' as PullRequest['state'], merged_at: null as unknown as string },
    ],
  ])('%s PR には出さない', (_, overrides) => {
    const { wrapper } = mountBadge(overrides);
    expect(wrapper.find('[data-merge-effects-badge]').exists()).toBe(false);
  });

  it('未適用の PR に印を出し、確認を経て PR 行のプロジェクトの口へ送る', async () => {
    const { wrapper, requests, invalidate } = mountBadge();
    const badge = wrapper.get('[data-merge-effects-badge]');
    expect(badge.text()).toBe('マージ済み（自動完了は未適用）');

    await badge.trigger('click');
    await flushPromises();
    expect(openDialog()?.textContent).toContain('#87 の自動完了は未適用です');
    expect(openDialog()?.textContent).toContain('再配送');

    button('確認済みにする…').click();
    await flushPromises();
    expect(document.body.querySelector('[data-merge-effects-confirm]')).not.toBeNull();
    expect(requests).toHaveLength(0);

    button('確認済みにする').click();
    await flushPromises();
    expect(requests).toHaveLength(1);
    expect(requests[0]!.method).toBe('POST');
    expect(new URL(requests[0]!.url).pathname).toBe(
      '/api/v1/tenants/tenant-1/projects/pr-project/forge/pull-requests/pr-1/merge-effects/acknowledge',
    );
    expect(invalidate).toHaveBeenCalledWith({
      queryKey: ['get', '/v1/tenants/{tenant_id}/projects/{project_id}/tasks/{id}/forge'],
    });
    expect(openDialog()).toBeNull();
  });

  it('失敗したらダイアログに残してエラーを出す', async () => {
    const { wrapper } = mountBadge({}, 409);
    await wrapper.get('[data-merge-effects-badge]').trigger('click');
    await flushPromises();
    button('確認済みにする…').click();
    await flushPromises();
    button('確認済みにする').click();
    await flushPromises();
    expect(document.body.querySelector('[role="alert"]')?.textContent).toBe(
      '確認済みにできませんでした',
    );
  });
});

describe('TaskForgeMergeEffectsBadge の trigger="none"', () => {
  it('札を描かず、外から openDialog で同じ確認を開ける', async () => {
    vi.stubGlobal('fetch', async () => new Response(null, { status: 200 }));
    const wrapper = mount(TaskForgeMergeEffectsBadge, {
      props: { tenantId: 'tenant-1', pullRequest, trigger: 'none' },
      global: { plugins: [[VueQueryPlugin, { queryClient: new QueryClient() }]] },
      attachTo: document.body,
    });

    expect(wrapper.find('[data-merge-effects-badge]').exists()).toBe(false);
    expect(openDialog()).toBeNull();

    (wrapper.vm as unknown as { openDialog: () => void }).openDialog();
    await wrapper.vm.$nextTick();
    expect(openDialog()?.textContent).toContain('#87 の自動完了は未適用です');
    wrapper.unmount();
  });
});
