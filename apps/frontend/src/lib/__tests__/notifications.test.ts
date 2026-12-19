import { describe, expect, it } from 'vitest';
import type { components } from '@/generated/api';
import { notificationHref, notificationText, unreadBadge } from '../notifications';

type NotificationItem = components['schemas']['NotificationItem'];

const PROJECT = { tenant_id: 't-1', id: 'p-1', key: 'FE' };
const TASK = { id: 'task-1', seq_id: 1, title: 'ログイン画面' };

function item(
  notification_type: string,
  payload: unknown,
  overrides: Partial<NotificationItem> = {},
): NotificationItem {
  return {
    id: 'n-1',
    notification_type,
    payload,
    project: PROJECT,
    task: TASK,
    cursor: 'c-1',
    read_at: null,
    created_at: '2026-12-01T00:00:00Z',
    ...overrides,
    // 古い行や未知の種別も保存されたまま返るので、型に合わない値も渡して試す
  } as NotificationItem;
}

describe('notificationText', () => {
  it.each([
    ['assigned', { assigned_by: 'alice', role: 'assignee' }, 'alice があなたを担当に追加しました'],
    [
      'mentioned',
      { author: 'bob', source: 'task_description' },
      'bob が説明文であなたにメンションしました',
    ],
    [
      'mentioned',
      { author: 'bob', source: 'comment' },
      'bob がコメントであなたにメンションしました',
    ],
    ['comment_added', { author: 'carol' }, 'carol がコメントしました'],
    [
      'status_changed',
      { changed_by: 'dave', from: 'Todo', to: 'Done' },
      'dave がステータスを Todo から Done へ変更しました',
    ],
    ['deadline_soon', { kind: 'soft' }, '仮締めが近づいています'],
    ['deadline_soon', { kind: 'hard' }, 'Deadlineが近づいています'],
    ['deadline_soon', { kind: 'other' }, '期限が近づいています'],
    [
      'review_round_created',
      { reviewer: 'erin', pr_number: 618, round: 2 },
      'erin が PR #618 のレビュー R2 を起票しました',
    ],
    [
      'review_finding_changed',
      {
        actor: 'frank',
        pr_number: 618,
        title: 'N+1',
        from: 'open',
        to: 'fixed',
        finding_id: 'f-1',
      },
      'frank が PR #618 の指摘「N+1」を open から fixed へ変更しました',
    ],
    [
      'pr_merged',
      { number: 42, title: '通知', repo_owner: 'koyori-app', repo_name: 'task' },
      'koyori-app/task の PR #42「通知」がマージされました',
    ],
    ['brand_new_kind', {}, 'brand_new_kind'],
  ])('%s の文を作る (%j)', (type, payload, expected) => {
    expect(notificationText(item(type, payload))).toBe(expected);
  });

  it('deadline_soon は期限の日時を末尾に足す', () => {
    const deadline = '2026-12-10T09:00:00Z';
    expect(notificationText(item('deadline_soon', { kind: 'hard', deadline }))).toBe(
      `Deadlineが近づいています（${new Date(deadline).toLocaleString('ja-JP')}）`,
    );
  });

  it.each([{}, null, 'oops', { assigned_by: 3n }, { assigned_by: { name: 'x' } }])(
    'payload が %s でも落ちずに「だれか」で出す',
    (payload) => {
      expect(notificationText(item('assigned', payload))).toBe(
        'だれか があなたを担当に追加しました',
      );
    },
  );
});

describe('notificationHref', () => {
  it('タスク系の通知はタスク詳細へ', () => {
    expect(notificationHref(item('assigned', {}), 'acme')).toBe('/acme/projects/FE/tasks/FE-1');
  });

  it('レビュー起票の通知は PR の詳細へ', () => {
    expect(
      notificationHref(item('review_round_created', { pr_number: 618 }, { task: null }), 'acme'),
    ).toBe('/acme/projects/FE/reviews/618');
  });

  it('指摘の通知は PR の詳細に指摘を付けて', () => {
    expect(
      notificationHref(
        item('review_finding_changed', { pr_number: 618, finding_id: 'f 1/2' }, { task: null }),
        'acme',
      ),
    ).toBe('/acme/projects/FE/reviews/618?finding=f%201%2F2');
  });

  it.each([{}, { pr_number: 0 }, { pr_number: -1 }, { pr_number: 1.5 }, { pr_number: 'x' }])(
    'PR 番号が無い・不正 (%j) ならレビュー一覧へ',
    (payload) => {
      expect(notificationHref(item('review_round_created', payload), 'acme')).toBe(
        '/acme/projects/FE/reviews',
      );
    },
  );

  it('マージの通知はタスクがあればタスク詳細、無ければ PR の詳細へ', () => {
    expect(notificationHref(item('pr_merged', { number: 42 }), 'acme')).toBe(
      '/acme/projects/FE/tasks/FE-1',
    );
    expect(notificationHref(item('pr_merged', { number: 42 }, { task: null }), 'acme')).toBe(
      '/acme/projects/FE/reviews/42',
    );
    expect(notificationHref(item('pr_merged', {}, { task: null }), 'acme')).toBe(
      '/acme/projects/FE/reviews',
    );
  });

  it('テナント・プロジェクト・タスクが分からなければリンクにしない', () => {
    expect(notificationHref(item('assigned', {}), null)).toBeNull();
    expect(notificationHref(item('review_round_created', { pr_number: 1 }), null)).toBeNull();
    expect(notificationHref(item('assigned', {}, { project: null }), 'acme')).toBeNull();
    expect(notificationHref(item('comment_added', {}, { task: null }), 'acme')).toBeNull();
  });
});

describe('unreadBadge', () => {
  it.each([
    [0, undefined],
    [-1, undefined],
    [1, '1'],
    [99, '99'],
    [100, '99+'],
    [1234, '99+'],
  ])('%i 件は %s', (count, expected) => {
    expect(unreadBadge(count)).toBe(expected);
  });
});
