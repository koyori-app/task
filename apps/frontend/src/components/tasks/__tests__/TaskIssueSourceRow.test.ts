import { describe, expect, it } from 'vitest';
import { mount } from '@vue/test-utils';

import type { components } from '@/generated/api';
import { pushFailureHint, pushFailureReason } from '@/lib/forge-issue';

import TaskIssueSourceRow from '../TaskIssueSourceRow.vue';

const issue: components['schemas']['TaskForgeIssue'] = {
  host: 'github',
  repo_owner: 'acme',
  repo_name: 'backend',
  number: 42,
  html_url: 'https://github.com/acme/backend/issues/42',
  state: 'open',
  last_synced_at: '2026-10-01T00:00:00Z',
  pending_push: false,
};

function mountWith(overrides: Partial<typeof issue> = {}) {
  return mount(TaskIssueSourceRow, { props: { issue: { ...issue, ...overrides } } });
}

describe('TaskIssueSourceRow', () => {
  it('owner/repo#N を Issue へのリンクにし、状態と最終同期を出す', () => {
    const wrapper = mountWith();
    const link = wrapper.get('a');
    expect(link.text()).toBe('acme/backend#42');
    expect(link.attributes('href')).toBe(issue.html_url);
    expect(link.attributes('rel')).toBe('noopener noreferrer');
    expect(wrapper.text()).toContain('取り込み元');
    expect(wrapper.text()).toContain('Open');
    expect(wrapper.text()).toContain('最終同期');
    expect(wrapper.text()).not.toContain('GitHub への反映待ち');
  });

  it.each([
    ['closed', 'Closed'],
    ['unknown', '状態不明'],
  ] as const)('状態 %s は %s と出す', (state, label) => {
    expect(mountWith({ state }).text()).toContain(label);
  });

  it('同期の時刻を控える前の行（last_synced_at が null）では最終同期を出さない', () => {
    expect(mountWith({ last_synced_at: null }).text()).not.toContain('最終同期');
  });

  it('pending_push なら反映待ちを出す', () => {
    expect(mountWith({ pending_push: true }).text()).toContain('GitHub への反映待ち');
  });

  it('反映待ちはリンクを作った連携のホストの名前で出す', () => {
    const wrapper = mountWith({
      host: 'forgejo',
      html_url: 'https://example.org/git/acme/backend/issues/42',
      pending_push: true,
    });
    expect(wrapper.text()).toContain('Forgejo への反映待ち');
    expect(wrapper.text()).not.toContain('GitHub');
  });

  it('状態と「取り込み元」は読み上げ専用で、見える文字にしない', () => {
    const wrapper = mountWith();
    expect(wrapper.findAll('.sr-only').map((el) => el.text())).toEqual(
      expect.arrayContaining(['取り込み元', 'Open']),
    );
    // 行の見える所（カードを除く）は owner/repo#N と最終同期だけ
    const row = wrapper.element.cloneNode(true) as HTMLElement;
    for (const el of row.querySelectorAll('.sr-only, [data-forge-issue-card]')) el.remove();
    expect(row.textContent).not.toContain('Open');
    expect(row.textContent).not.toContain('取り込み元');
  });

  it('ホバーカードに owner/repo#N・題・最終同期を出す', () => {
    const wrapper = mount(TaskIssueSourceRow, { props: { issue, title: 'ログインできない' } });
    const card = wrapper.get('[data-forge-issue-card]');
    expect(card.text()).toContain('acme/backend#42');
    expect(card.text()).toContain('ログインできない');
    expect(card.text()).toContain('最終同期');
  });

  it('反映待ちの間は、最終同期の所に警告色で出す（カードにも出す）', () => {
    const wrapper = mountWith({ pending_push: true });
    const row = wrapper.element.cloneNode(true) as HTMLElement;
    for (const el of row.querySelectorAll('[data-forge-issue-card]')) el.remove();
    expect(row.textContent).toContain('GitHub への反映待ち');
    expect(row.textContent).not.toContain('最終同期');
    expect(wrapper.get('[data-forge-issue-card]').text()).toContain('GitHub への反映待ち');
  });

  /** ホバーカードを除いた、行の見える所の文字 */
  function rowText(wrapper: ReturnType<typeof mountWith>) {
    const row = wrapper.element.cloneNode(true) as HTMLElement;
    for (const el of row.querySelectorAll('[data-forge-issue-card]')) el.remove();
    return row.textContent;
  }

  it.each([
    ['github', 'GitHub'],
    ['forgejo', 'Forgejo'],
    ['gitlab', 'GitLab'],
  ])('書き戻しをやめたら、最終同期の所に %s へ反映できなかったと出す', (host, label) => {
    const text = rowText(
      mountWith({ host, push_failed_at: '2026-10-02T00:00:00Z', push_failure_status: 403 }),
    );
    expect(text).toContain(`${label} へ反映できませんでした`);
    expect(text).not.toContain('最終同期');
  });

  it('反映待ちの間は、前の失敗が残っていても反映待ちを出す', () => {
    const wrapper = mountWith({
      pending_push: true,
      push_failed_at: '2026-10-02T00:00:00Z',
      push_failure_status: 422,
    });
    expect(wrapper.text()).toContain('GitHub への反映待ち');
    expect(wrapper.text()).not.toContain('反映できませんでした');
  });

  it('「もう一度反映」は、反映できなかったときだけホバーカードの外に出す', async () => {
    const failed = { push_failed_at: '2026-10-02T00:00:00Z', push_failure_status: 403 };
    const retry = (wrapper: ReturnType<typeof mountWith>) =>
      wrapper.findAll('button').find((button) => button.text() === 'もう一度反映');
    expect(retry(mountWith())).toBeUndefined();
    expect(retry(mountWith({ ...failed, pending_push: true }))).toBeUndefined();

    const wrapper = mountWith(failed);
    expect(retry(wrapper)!.element.closest('[data-forge-issue-card]')).toBeNull();
    await retry(wrapper)!.trigger('click');
    expect(wrapper.emitted('retry')).toHaveLength(1);
  });

  it('ホバーカードに、反映できなかった理由と案内、最後に揃った時刻を出す', () => {
    const card = mountWith({
      push_failed_at: '2026-10-02T00:00:00Z',
      push_failure_status: 422,
    }).get('[data-forge-issue-card]');
    expect(card.text()).toContain('GitHub へ反映できませんでした');
    expect(card.text()).toContain('本文が長すぎるなど');
    expect(card.text()).toContain('タスクを直して保存すると、もう一度反映します。');
    expect(card.text()).toContain('最終同期');
  });

  it.each([
    [422, '内容が受け付けられませんでした', 'タスクを直して保存すると'],
    [403, '書き込む権限がありません', '権限を直してから「もう一度反映」を押して'],
    [404, 'Issue が見つかりません', null],
    [410, 'Issue が見つかりません', null],
    [
      null,
      'この Issue は同期の対象でなくなりました',
      'Issue を同期の対象に戻してから「もう一度反映」を押して',
    ],
    [
      undefined,
      'この Issue は同期の対象でなくなりました',
      'Issue を同期の対象に戻してから「もう一度反映」を押して',
    ],
    [500, null, null],
  ])('状態コード %s の理由と案内', (status, reason, hint) => {
    if (reason) expect(pushFailureReason(status)).toContain(reason);
    else expect(pushFailureReason(status)).toBeNull();
    if (hint) expect(pushFailureHint(status)).toContain(hint);
    else expect(pushFailureHint(status)).toBeNull();
  });

  it('http(s) 以外の URL はリンクにしない', () => {
    const wrapper = mountWith({ html_url: 'javascript:alert(1)' });
    expect(wrapper.find('a').exists()).toBe(false);
    expect(wrapper.text()).toContain('acme/backend#42');
  });
});
