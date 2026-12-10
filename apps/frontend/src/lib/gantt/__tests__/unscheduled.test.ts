import { describe, expect, it } from 'vitest';

import { matchesMembers, UNASSIGNED_MEMBER } from '@/lib/calendar/filters';

import { memberScope, projectScope, type UnscheduledFilter } from '../unscheduled';

describe('projectScope', () => {
  it('プロジェクトのガントは、そのプロジェクトで絞る', () => {
    expect(projectScope('p-rel')).toEqual({ project_id: ['p-rel'] });
  });

  it('テナントのガントは絞らない', () => {
    expect(projectScope(null)).toEqual({});
    expect(projectScope(undefined)).toEqual({});
  });
});

/**
 * API（schedule.rs の unscheduled_tasks_query）の担当者の絞りの写し: user_id のいずれかが担当して
 * いれば通し、担当者のいない課題は include_unassigned の時だけ通す。どちらも無ければ絞らない
 */
function serverMatches(task: { assignees: { user_id: string }[] }, scope: UnscheduledFilter) {
  const userIds = scope.user_id ?? [];
  if (!userIds.length && !scope.include_unassigned) return true;
  if (!task.assignees.length) return !!scope.include_unassigned;
  return task.assignees.some((a) => userIds.includes(a.user_id));
}

describe('memberScope（期間なし N 件の数え方を API に渡す）', () => {
  // 担当なし・一人・複数担当の混在
  const tasks = [
    { id: 'none-1', assignees: [] },
    { id: 'none-2', assignees: [] },
    { id: 'u1', assignees: [{ user_id: 'u-1' }] },
    { id: 'u2', assignees: [{ user_id: 'u-2' }] },
    { id: 'u1u2', assignees: [{ user_id: 'u-1' }, { user_id: 'u-2' }] },
    { id: 'u2u3', assignees: [{ user_id: 'u-2' }, { user_id: 'u-3' }] },
  ];
  const selections = [
    [],
    ['u-1'],
    ['u-2'],
    ['u-3'],
    [UNASSIGNED_MEMBER],
    [UNASSIGNED_MEMBER, 'u-1'],
    ['u-2', 'u-3'],
    ['u-3', UNASSIGNED_MEMBER],
    ['u-9'],
  ];

  it.each(selections)(
    '選び方 %j: 旧い数え方（クライアントで絞る）と同じ課題を数える',
    (...members) => {
      const old = tasks
        .filter((task) => matchesMembers(task, members, { unassigned: UNASSIGNED_MEMBER }))
        .map((task) => task.id);
      const scope = memberScope(members);
      expect(tasks.filter((task) => serverMatches(task, scope)).map((task) => task.id)).toEqual(
        old,
      );
    },
  );

  it('API に渡す形', () => {
    expect(memberScope([])).toEqual({});
    expect(memberScope(['u-1', 'u-2'])).toEqual({ user_id: ['u-1', 'u-2'] });
    expect(memberScope([UNASSIGNED_MEMBER])).toEqual({ include_unassigned: true });
    expect(memberScope([UNASSIGNED_MEMBER, 'u-1'])).toEqual({
      user_id: ['u-1'],
      include_unassigned: true,
    });
  });
});
