import {
  tokenizeTaskQuery,
  serializeTaskQuery,
  type TaskQueryKey,
  type QueryToken,
} from './tokenize';
import { normalizeQueryValue } from './suggest';
import type { TaskListSortingState } from '@/components/tasks/task-list-sort';
export function qualifierValues(expr: string, key: TaskQueryKey, negated = false): string[] {
  const t = tokenizeTaskQuery(expr).find(
    (t) => t.kind === 'qualifier' && t.key === key && t.negated === negated,
  );
  return t?.kind === 'qualifier' ? t.values : [];
}
export function setQualifierValues(
  expr: string,
  key: TaskQueryKey,
  values: string[],
  negated = false,
): string {
  const tokens = tokenizeTaskQuery(expr);
  const at = tokens.findIndex(
    (t) => t.kind === 'qualifier' && t.key === key && t.negated === negated,
  );
  const t: QueryToken = { kind: 'qualifier', key, values, negated, start: 0, end: 0 };
  if (at < 0) {
    if (values.length) tokens.push(t);
  } else if (values.length) tokens[at] = t;
  else tokens.splice(at, 1);
  return serializeTaskQuery(tokens);
}
/**
 * 同じキー・同じ符号（既定は除外でない項）の項すべてから、値を大小・`@` をそろえて外す。
 * 値が空になった項は消す。同じキーの項が複数あっても、最初の項だけでなく持っている項を直す。
 */
export function removeQualifierValue(
  expr: string,
  key: TaskQueryKey,
  value: string,
  negated = false,
): string {
  const target = normalizeQueryValue(key, value);
  return serializeTaskQuery(
    tokenizeTaskQuery(expr).flatMap((t): QueryToken[] => {
      if (t.kind !== 'qualifier' || t.key !== key || t.negated !== negated) return [t];
      const values = t.values.filter((v) => normalizeQueryValue(key, v) !== target);
      return values.length ? [{ ...t, values }] : [];
    }),
  );
}
export function toggleFlag(expr: string, key: TaskQueryKey, value: string, on: boolean): string {
  const removed = removeQualifierValue(expr, key, value);
  if (!on) return removed;
  if (key === 'no' || key === 'is') {
    const tokens = tokenizeTaskQuery(removed);
    tokens.push({ kind: 'qualifier', key, values: [value], negated: false, start: 0, end: 0 });
    return serializeTaskQuery(tokens);
  }
  return setQualifierValues(removed, key, [...qualifierValues(removed, key), value]);
}
export function hasQualifierValue(
  expr: string,
  key: TaskQueryKey,
  value: string,
  negated = false,
): boolean {
  const target = normalizeQueryValue(key, value);
  return tokenizeTaskQuery(expr).some(
    (t) =>
      t.kind === 'qualifier' &&
      t.key === key &&
      t.negated === negated &&
      t.values.some((v) => normalizeQueryValue(key, v) === target),
  );
}
/** 符号付きの `is:` などを切り替える。付けるときは逆の符号の同じ値を外し、矛盾した 0 件の条件を作らない */
export function toggleSignedFlag(
  expr: string,
  key: TaskQueryKey,
  value: string,
  negated: boolean,
  on: boolean,
): string {
  const removed = removeQualifierValue(expr, key, value, negated);
  if (!on) return removed;
  const tokens = tokenizeTaskQuery(removeQualifierValue(removed, key, value, !negated));
  tokens.push({ kind: 'qualifier', key, values: [value], negated, start: 0, end: 0 });
  return serializeTaskQuery(tokens);
}
export function hasFilter(expr: string): boolean {
  return tokenizeTaskQuery(expr).some((t) => t.kind !== 'qualifier' || t.key !== 'sort');
}
function isDefaultHiddenBlocked(t: QueryToken): boolean {
  return (
    t.kind === 'qualifier' &&
    t.key === 'is' &&
    t.negated &&
    t.values.length === 1 &&
    normalizeQueryValue('is', t.values[0]!) === 'blocked'
  );
}
/** 並び順と、一覧の既定の `-is:blocked` のほかに条件があるか */
export function hasNonDefaultFilter(expr: string): boolean {
  return tokenizeTaskQuery(expr).some(
    (t) => !isDefaultHiddenBlocked(t) && (t.kind !== 'qualifier' || t.key !== 'sort'),
  );
}
/**
 * `-is:blocked` で隠しているブロック中のタスクを数える条件式。
 * `-is:blocked` と並び順を外して `is:blocked` を足す。隠していなければ null
 */
export function hiddenBlockedCountQuery(expr: string): string | null {
  if (!hasQualifierValue(expr, 'is', 'blocked', true)) return null;
  if (hasQualifierValue(expr, 'is', 'blocked')) return null;
  const tokens = tokenizeTaskQuery(removeQualifierValue(expr, 'is', 'blocked', true)).filter(
    (t) => t.kind !== 'qualifier' || t.key !== 'sort',
  );
  tokens.push({
    kind: 'qualifier',
    key: 'is',
    values: ['blocked'],
    negated: false,
    start: 0,
    end: 0,
  });
  return serializeTaskQuery(tokens);
}
const fields = new Set([
  'title',
  'assignee',
  'priority',
  'due',
  'key',
  'status',
  'created',
  'updated',
]);
export function sortOf(expr: string): TaskListSortingState {
  const value = qualifierValues(expr, 'sort')[0]?.toLowerCase();
  if (!value) return [];
  const match = /^(.+?)(?:-(asc|desc))?$/.exec(value);
  if (!match || !fields.has(match[1]!)) return [];
  return [
    {
      id: match[1] === 'due' ? 'due_date' : match[1]!,
      desc: match[2] ? match[2] === 'desc' : ['created', 'updated'].includes(match[1]!),
    },
  ];
}
export function setSort(expr: string, sorting: TaskListSortingState): string {
  const first = sorting[0];
  const clean = serializeTaskQuery(
    tokenizeTaskQuery(expr).filter((t) => t.kind !== 'qualifier' || t.key !== 'sort'),
  );
  return first
    ? setQualifierValues(clean, 'sort', [
        `${first.id === 'due_date' ? 'due' : first.id}${first.desc ? '-desc' : ''}`,
      ])
    : clean;
}
