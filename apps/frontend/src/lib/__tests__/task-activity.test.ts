import { describe, expect, it } from 'vitest';

import { activityText, type ActivityItem } from '@/lib/task-activity';

function text(event_type: string, payload: unknown) {
  return activityText({ id: 'x', created_at: '', event_type, payload } as ActivityItem);
}

// ダッシュボードの「最近のアクティビティ」が文のまま使う
describe('activityText', () => {
  // backend の add_relation は blocked_by で追加しても type を "blocks" にして記録する。
  // 向きは分からないので断定しない
  it.each([
    ['blocks', 'タスク #55 との依存関係を追加しました'],
    ['blocked_by', 'タスク #55 との依存関係を追加しました'],
  ])('関係の追加（type: %s）は向きを出さず相手だけを表示する', (type, expected) => {
    expect(text('relation_added', { type, target_seq_id: 55 })).toBe(expected);
  });

  it('説明の版の削除は本文を出さずに文で表示する', () => {
    expect(
      text('description_revision_deleted', {
        revision_id: 'r1',
        revision_created_at: '2026-12-01T00:00:00Z',
        revision_editor_id: null,
      }),
    ).toBe('説明の変更履歴から版を削除しました');
  });

  it('関係の追加で相手が分からなければ従来の文言を出す', () => {
    expect(text('relation_added', {})).toBe('関連タスクを追加しました');
  });

  // remove_relation は実際の向きを記録する
  it.each([
    [
      'relation_removed',
      { type: 'blocks', target_seq_id: 55 },
      'タスク #55 をブロックする関係を解除しました',
    ],
    [
      'relation_removed',
      { type: 'blocked_by', target_seq_id: 55 },
      'タスク #55 にブロックされる関係を解除しました',
    ],
    ['relation_removed', {}, '関連タスクを外しました'],
  ])('関係の解除 %s %j を向きと相手つきで表示する', (event_type, payload, expected) => {
    expect(text(event_type, payload)).toBe(expected);
  });

  it.each([
    ['critical_fire', '緊急'],
    ['critical', '重大'],
    ['high', '高'],
    ['medium', '中'],
    ['low', '低'],
    ['trivial', '些細'],
    // 表にない値は隠さずそのまま出す
    ['urgent', 'urgent'],
  ])('優先度の変更 %s を日本語で表示する', (to, label) => {
    expect(text('priority_changed', { from: 'low', to })).toBe(`優先度を ${label} に変更しました`);
  });

  it('種別の付け替えは新しい種別の名前を出し、外したときはその旨を出す', () => {
    expect(text('task_type_changed', { from: 'タスク', to: 'バグ' })).toBe(
      '種別を バグ に変更しました',
    );
    expect(text('task_type_changed', { from: 'バグ', to: null })).toBe('種別を外しました');
  });

  it.each([
    ['assignee_completed', { user_id: 'u1' }, '自分の担当分を完了にしました'],
    ['assignee_reopened', { user_id: 'u1' }, '自分の担当分の完了を取り消しました'],
    [
      'completion_rule_changed',
      { require_all_assignees_done: true },
      '担当者全員の完了を必須にしました',
    ],
    [
      'completion_rule_changed',
      { require_all_assignees_done: false },
      '担当者全員の完了の必須を解除しました',
    ],
  ])('担当者ごとの完了 %s %j を表示する', (event_type, payload, expected) => {
    expect(text(event_type, payload)).toBe(expected);
  });

  it.each([
    [{ members_only: true }, 'タスクをメンバーのみにしました'],
    [{ members_only: false }, 'タスクのメンバーのみを解除しました'],
    [{ members_only: true, comment_id: 'c1' }, 'コメントをメンバーのみにしました'],
    [{ members_only: false, comment_id: 'c1' }, 'コメントのメンバーのみを解除しました'],
  ])('表示制限の変更 %j を表示する', (payload, expected) => {
    expect(text('visibility_changed', payload)).toBe(expected);
  });

  it.each([
    ['label_added', { label_id: 'label-1', name: 'バグ' }, 'ラベル「バグ」を追加しました'],
    ['label_removed', { label_id: 'label-1', name: 'バグ' }, 'ラベル「バグ」を外しました'],
    ['label_added', {}, 'ラベルを追加しました'],
    ['label_removed', {}, 'ラベルを外しました'],
  ])('ラベルの変更 %s %j を表示する', (event_type, payload, expected) => {
    expect(text(event_type, payload)).toBe(expected);
  });
});
