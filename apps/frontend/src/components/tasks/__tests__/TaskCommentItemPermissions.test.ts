import { mount } from '@vue/test-utils';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

import type { CommentThread } from '@/composables/useTaskComments';

import TaskCommentItem from '../TaskCommentItem.vue';
import CommentEditorStub from './comment-editor-stub';
import { failEndpoints } from '@/test-setup/failing-endpoints';

// コメントの本文の描画の口（POST /internal/render-description）は通信の失敗で答え、素の本文に倒す
beforeEach(() => {
  failEndpoints('/internal/render-description');
});
afterEach(() => vi.unstubAllGlobals());

const author = { id: 'u-author', name: '田中', avatar_url: null };

function comment(overrides: Partial<CommentThread> = {}): CommentThread {
  return {
    id: 'c-1',
    body: '本文',
    is_deleted: false,
    created_at: '2026-08-19T00:00:00Z',
    updated_at: '2026-08-19T00:00:00Z',
    user: author,
    replies: [],
    reactions: [],
    ...overrides,
  };
}

function mountItem(
  props: {
    currentUserId?: string | null;
    isTenantAdmin?: boolean;
    comment?: Partial<CommentThread>;
    onSetVisibility?: (membersOnly: boolean) => Promise<boolean>;
  } = {},
) {
  const { comment: overrides, ...rest } = props;
  return mount(TaskCommentItem, {
    attachTo: document.body,
    global: { stubs: { CommentEditor: CommentEditorStub } },
    props: {
      comment: comment(overrides),
      onUpdate: async () => true,
      onDelete: async () => true,
      ...rest,
    },
  });
}

function menuLabels(wrapper: ReturnType<typeof mountItem>) {
  // Dropdown は項目の外に「項目がありません」の行を置くので、操作の行だけを数える
  return wrapper
    .findAll('[role="menuitem"]')
    .map((item) => item.text())
    .filter((label) => label !== '項目がありません');
}

/**
 * 編集は投稿者だけ、削除は投稿者とテナントのオーナー・Admin だけを backend が通す。
 * 通らない人にはメニューの行を出さない（押してから拒否される形にしない）。
 */
describe('TaskCommentItem の操作の権限', () => {
  it('他人のコメントは、オーナーか Admin でなければ編集も削除も出さず、⋯ 自体も出さない', () => {
    const wrapper = mountItem({ currentUserId: 'u-other' });
    expect(menuLabels(wrapper)).toEqual([]);
    expect(wrapper.find('[aria-label="コメントの操作"]').exists()).toBe(false);
  });

  it('自分のコメントには、編集と削除を出す', () => {
    const wrapper = mountItem({ currentUserId: author.id });
    expect(menuLabels(wrapper)).toEqual(['コメントを編集', 'コメントを削除']);
  });

  it('他人のコメントでも、テナントのオーナーと Admin には削除だけを出す', () => {
    const wrapper = mountItem({ currentUserId: 'u-other', isTenantAdmin: true });
    expect(menuLabels(wrapper)).toEqual(['コメントを削除']);
  });

  it('自分のコメントのテナントのオーナーと Admin には、編集と削除を出す', () => {
    const wrapper = mountItem({ currentUserId: author.id, isTenantAdmin: true });
    expect(menuLabels(wrapper)).toEqual(['コメントを編集', 'コメントを削除']);
  });

  it('ログイン中の利用者が分からない間は、自分のコメントにも出さない', () => {
    const wrapper = mountItem({ currentUserId: null });
    expect(menuLabels(wrapper)).toEqual([]);
    expect(wrapper.find('[aria-label="コメントの操作"]').exists()).toBe(false);
  });

  it('API が can_manage_visibility を返した他人のコメントには、投稿者本人やプロジェクト Admin にも表示制限の切替を出す', () => {
    const wrapper = mountItem({
      currentUserId: 'u-other',
      comment: { can_manage_visibility: true },
      onSetVisibility: async () => true,
    });
    expect(menuLabels(wrapper)).toEqual(['メンバーのみにする']);

    const hidden = mountItem({
      currentUserId: 'u-other',
      comment: { can_manage_visibility: false },
      onSetVisibility: async () => true,
    });
    expect(menuLabels(hidden)).toEqual([]);
  });
});
