import { afterEach, describe, expect, it, vi } from 'vitest';
import { config, enableAutoUnmount, flushPromises, mount } from '@vue/test-utils';
import { QueryClient, VueQueryPlugin } from '@tanstack/vue-query';
import type { components } from '@/generated/api';

// 説明の編集器（CodeMirror 一式）は編集に入るまで読まない。読み込みを試験から止めて、
// 読み込み前に編集へ入ったときの表示とフォーカスを見る
const editor = vi.hoisted(() => {
  let release!: () => void;
  return {
    loads: 0,
    focus: vi.fn(),
    gate: new Promise<void>((resolve) => {
      release = resolve;
    }),
    release: () => release(),
  };
});
vi.mock('@/components/markdown/MarkdownEditor.vue', async () => {
  editor.loads += 1;
  await editor.gate;
  const { defineComponent, h } = await import('vue');
  return {
    __esModule: true,
    default: defineComponent({
      name: 'MarkdownEditorStub',
      props: { modelValue: { type: String, default: '' } },
      setup(props, { attrs, expose }) {
        expose({ focus: editor.focus });
        return () => h('textarea', { ...attrs, value: props.modelValue });
      },
    }),
  };
});

import TaskDetailHub from '../TaskDetailHub.vue';

enableAutoUnmount(afterEach);
config.global.plugins = [[VueQueryPlugin, { queryClient: new QueryClient() }]];

const task: components['schemas']['TaskDetailResponse'] = {
  assignees: [],
  created_at: '2026-07-16T00:00:00Z',
  custom_field_values: [],
  reactions: [],
  attachments: [],
  id: 'task-id',
  is_archived: false,
  labels: [],
  priority: 'Medium',
  progress_pct: 30,
  project_id: 'project-id',
  seq_id: 1,
  title: 'Test task',
  status_id: 'status-id',
  description: '本文',
  updated_at: '2026-07-16T00:00:00Z',
};

const mountHub = () =>
  mount(TaskDetailHub, {
    props: {
      task,
      // 描画済みの説明があるときだけ ✏ のボタンが出る
      descriptionHtml: '<p>本文</p>',
      descriptionSource: '本文',
      projectKey: 'TEST',
      statuses: [],
      statusId: task.status_id,
    },
    attachTo: document.body,
  });

describe('TaskDetailHub の説明の編集器の遅延読み込み', () => {
  it('閲覧では読まず、編集に入ってから読み、読み終えたら編集器にフォーカスする', async () => {
    const wrapper = mountHub();
    await flushPromises();
    expect(editor.loads).toBe(0);

    await wrapper.get('button[aria-label="説明を編集"]').trigger('click');
    await flushPromises();
    expect(editor.loads).toBe(1);
    expect(wrapper.find('textarea[aria-label="説明"]').exists()).toBe(false);
    expect(editor.focus).not.toHaveBeenCalled();

    editor.release();
    await vi.waitFor(() => expect(wrapper.find('textarea[aria-label="説明"]').exists()).toBe(true));
    expect((wrapper.get('textarea[aria-label="説明"]').element as HTMLTextAreaElement).value).toBe(
      '本文',
    );
    expect(editor.focus).toHaveBeenCalledOnce();

    // 読み込み済みなら、次に編集へ入ったときはその描画で出てすぐフォーカスする
    await wrapper.get('textarea[aria-label="説明"]').trigger('keydown', { key: 'Escape' });
    await flushPromises();
    editor.focus.mockClear();
    await wrapper.get('button[aria-label="説明を編集"]').trigger('click');
    await flushPromises();
    expect(editor.focus).toHaveBeenCalledOnce();
  });
});
