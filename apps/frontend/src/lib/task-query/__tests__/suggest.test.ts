import { describe, it, expect } from 'vitest';
import {
  suggestionContext,
  keyCandidates,
  valueCandidates,
  applySuggestion,
  normalizeQueryValue,
} from '../suggest';
import {
  hasNonDefaultFilter,
  hasQualifierValue,
  hiddenBlockedCountQuery,
  removeQualifierValue,
  toggleFlag,
  toggleSignedFlag,
} from '../edit';
import { serializeTaskQuery, tokenizeTaskQuery } from '../tokenize';
import { describeTaskQueryError, taskQueryErrorsOf } from '../errors';
describe('normalizeQueryValue', () => {
  it('drops @ from usernames but keeps it on @me, which only the backend reads as myself', () => {
    expect(normalizeQueryValue('author', '@ALICE')).toBe('alice');
    expect(normalizeQueryValue('assignee', 'alice')).toBe('alice');
    expect(normalizeQueryValue('author', '@ME')).toBe('@me');
    expect(normalizeQueryValue('author', 'me')).toBe('me');
    expect(normalizeQueryValue('label', '@Bug')).toBe('@bug');
  });
});
describe('query completion', () => {
  it('distinguishes words, keys and the active comma-separated value', () => {
    expect(suggestionContext('word', 4)).toBeNull();
    expect(suggestionContext('-la', 3)).toMatchObject({
      kind: 'keys',
      prefix: 'la',
      negated: true,
    });
    expect(suggestionContext('label:bug,f', 11)).toMatchObject({
      kind: 'values',
      key: 'label',
      chosen: ['bug'],
      prefix: 'f',
    });
    expect(suggestionContext('status:"In', 10)).toMatchObject({ kind: 'values', prefix: 'In' });
    expect(keyCandidates('la')[0]?.value).toBe('label');
  });
  it('completes keys and partial values without committing, adding a comma after the value', () => {
    const context = suggestionContext('label:b', 7)!;
    const candidates = valueCandidates('label', 'b', {
      labels: [
        { id: '1', name: 'debug' },
        { id: '2', name: 'bug' },
      ],
    });
    expect(candidates[0]?.value).toBe('bug');
    expect(applySuggestion('label:b', context, candidates[0]!)).toEqual({
      draft: 'label:bug,',
      caret: 10,
      commit: false,
    });
    expect(applySuggestion('la', suggestionContext('la', 2)!, keyCandidates('la')[0]!)).toEqual({
      draft: 'label:',
      caret: 6,
      commit: false,
    });
  });
  const apply = (draft: string, caret: number, candidate: Parameters<typeof applySuggestion>[2]) =>
    applySuggestion(draft, suggestionContext(draft, caret)!, candidate);
  it('commits exact matches, single-value keys and the none row right away', () => {
    expect(apply('label:BUG', 9, { value: 'bug', label: 'bug' })).toEqual({
      draft: 'label:bug',
      caret: 9,
      commit: true,
    });
    expect(apply('sort:', 5, { value: 'created', label: '作成日' })).toEqual({
      draft: 'sort:created',
      caret: 12,
      commit: true,
    });
    expect(
      apply('label:bug,', 10, { value: 'label', label: 'ラベルなし', key: 'no' }),
    ).toMatchObject({ draft: 'no:label', commit: true });
  });
  it('keeps chosen values, negation, trailing words and quoting when picking', () => {
    expect(apply('label:bug,b', 11, { value: 'bugfix', label: 'bugfix' })).toMatchObject({
      draft: 'label:bug,bugfix,',
      commit: false,
    });
    expect(apply('-label:b', 8, { value: 'bug', label: 'bug' })).toMatchObject({
      draft: '-label:bug,',
      commit: false,
    });
    expect(apply('label:b 通知', 7, { value: 'bug', label: 'bug' })).toEqual({
      draft: 'label:bug, 通知',
      caret: 10,
      commit: false,
    });
    const quoted = apply('status:', 7, { value: 'In Progress', label: 'In Progress' });
    expect(quoted).toEqual({
      draft: 'status:"In Progress",',
      caret: 'status:"In Progress",'.length,
      commit: false,
    });
  });
  it('hides chosen values and the none row once a value is chosen', () => {
    const data = {
      labels: [
        { id: '1', name: 'bug' },
        { id: '2', name: 'feature' },
      ],
      members: [{ id: '3', username: 'alice' }],
    };
    expect(valueCandidates('label', '', data, ['BUG']).map((c) => c.label)).toEqual(['feature']);
    expect(valueCandidates('label', '', data).map((c) => c.label)).toEqual([
      'bug',
      'feature',
      'ラベルなし',
    ]);
    const assignees = valueCandidates('assignee', '', data, ['@alice']).map((c) => c.value);
    expect(assignees).not.toContain('alice');
    expect(assignees).toContain('@me');
    expect(assignees).not.toContain('assignee');
  });
  it('serializes single-value flags as separate AND terms', () => {
    expect(toggleFlag('is:archived', 'is', 'subtask', true)).toBe('is:archived is:subtask');
    expect(toggleFlag('is:archived is:subtask', 'is', 'archived', false)).toBe('is:subtask');
  });
  it('distinguishes query errors from failures with retry', () => {
    expect(taskQueryErrorsOf({ message: 'server-error' })).toBeNull();
    const error = {
      code: 'unknown-value' as const,
      key: 'status',
      value: '無い',
      term: 'status:無い',
    };
    expect(taskQueryErrorsOf({ message: 'invalid-task-query', errors: [error] })).toEqual([error]);
    expect(describeTaskQueryError(error)).toBe('「無い」というステータスはありません');
  });
});

it('prioritizes exact values and matches usernames with @', () => {
  expect(valueCandidates('priority', 'CRITICAL', {})[0]?.value).toBe('critical');
  expect(
    valueCandidates('assignee', '@ALICE', { members: [{ id: '1', username: 'alice' }] })[0]?.value,
  ).toBe('alice');
  expect(
    valueCandidates('author', '@ALICE', { members: [{ id: '1', username: 'alice' }] })[0]?.value,
  ).toBe('alice');
});
it('keeps members starting with "me" while @me is typed, with @me first', () => {
  const values = valueCandidates('assignee', '@me', {
    members: [{ id: '1', username: 'meg' }],
  }).map((c) => c.value);
  expect(values.slice(0, 2)).toEqual(['@me', 'meg']);
});

describe('created via conditions', () => {
  it('suggests automated after is: and -is:', () => {
    const values = valueCandidates('is', 'auto', {}).map((c) => c.value);
    expect(values).toEqual(['automated']);
  });
});

describe('blocked conditions', () => {
  it('suggests blocked and blocking after is: and -is:', () => {
    for (const draft of ['is:', '-is:']) {
      const context = suggestionContext(draft, draft.length);
      expect(context).toMatchObject({ kind: 'values', key: 'is' });
      const values = valueCandidates('is', '', {}).map((c) => c.value);
      expect(values).toEqual(expect.arrayContaining(['blocked', 'blocking']));
    }
  });
  it('removes only the term with the requested sign', () => {
    expect(removeQualifierValue('-is:blocked is:subtask', 'is', 'blocked', true)).toBe(
      'is:subtask',
    );
    expect(removeQualifierValue('-is:blocked is:subtask', 'is', 'blocked')).toBe(
      '-is:blocked is:subtask',
    );
    expect(hasQualifierValue('-IS:Blocked', 'is', 'blocked', true)).toBe(true);
    expect(hasQualifierValue('-is:blocked', 'is', 'blocked')).toBe(false);
  });
  it('switches -is:blocked and is:blocked exclusively', () => {
    expect(toggleSignedFlag('-is:blocked', 'is', 'blocked', false, true)).toBe('is:blocked');
    expect(toggleSignedFlag('is:blocked label:a', 'is', 'blocked', true, true)).toBe(
      'label:a -is:blocked',
    );
    expect(toggleSignedFlag('-is:blocked is:blocking', 'is', 'blocked', true, false)).toBe(
      'is:blocking',
    );
    expect(toggleSignedFlag('', 'is', 'blocking', false, true)).toBe('is:blocking');
  });
  it('treats the default -is:blocked and sort as no filter', () => {
    expect(hasNonDefaultFilter('-is:blocked')).toBe(false);
    expect(hasNonDefaultFilter('-is:blocked sort:title')).toBe(false);
    expect(hasNonDefaultFilter('')).toBe(false);
    expect(hasNonDefaultFilter('is:blocked')).toBe(true);
    expect(hasNonDefaultFilter('-is:blocked label:a')).toBe(true);
    expect(hasNonDefaultFilter('-is:blocking')).toBe(true);
  });
  it('builds the hidden blocked count query only while blocked tasks are hidden', () => {
    expect(hiddenBlockedCountQuery('-is:blocked')).toBe('is:blocked');
    expect(hiddenBlockedCountQuery('label:a -is:blocked sort:title')).toBe('label:a is:blocked');
    expect(hiddenBlockedCountQuery('')).toBeNull();
    expect(hiddenBlockedCountQuery('is:blocked')).toBeNull();
    expect(hiddenBlockedCountQuery('-is:blocked is:blocked')).toBeNull();
  });
  it('keeps other terms intact for random sequences', () => {
    const pool = [
      'label:a',
      '-label:b',
      'is:subtask',
      '-is:blocked',
      'is:blocked',
      'is:blocking',
      '"two words"',
      'word',
      'sort:title',
      'status:"In Progress"',
    ];
    let seed = 42;
    const next = () => (seed = (seed * 1103515245 + 12345) % 2147483648);
    for (let i = 0; i < 200; i++) {
      const terms = Array.from({ length: next() % 6 }, () => pool[next() % pool.length]!);
      const expr = terms.join(' ');
      // 往復で崩れない
      const once = serializeTaskQuery(tokenizeTaskQuery(expr));
      expect(serializeTaskQuery(tokenizeTaskQuery(once))).toBe(once);
      // 付けたら逆符号は消え、ほかの項は残る（並びは serialize が整える）
      const on = toggleSignedFlag(expr, 'is', 'blocked', true, true);
      expect(hasQualifierValue(on, 'is', 'blocked', true)).toBe(true);
      expect(hasQualifierValue(on, 'is', 'blocked')).toBe(false);
      const others = (q: string) =>
        tokenizeTaskQuery(q)
          .filter(
            (t) => !(t.kind === 'qualifier' && t.key === 'is' && t.values.includes('blocked')),
          )
          .map((t) => serializeTaskQuery([t]))
          .sort();
      expect(others(on)).toEqual(others(expr));
    }
  });
});
