import { describe, expect, it } from 'vitest';
import { taskCreatedViaLabel } from '../task-created-via';

describe('taskCreatedViaLabel', () => {
  it('names each automated route and hides user and missing ones', () => {
    expect(taskCreatedViaLabel('user')).toBeNull();
    expect(taskCreatedViaLabel(null)).toBeNull();
    expect(taskCreatedViaLabel(undefined)).toBeNull();
    expect(taskCreatedViaLabel('api')).toBe('API');
    expect(taskCreatedViaLabel('mcp')).toBe('MCP');
    expect(taskCreatedViaLabel('review')).toBe('レビュー指摘の繰り延べ');
    expect(taskCreatedViaLabel('issue_sync')).toBe('issue の取り込み');
    expect(taskCreatedViaLabel('webhook')).toBe('自動');
  });
});
