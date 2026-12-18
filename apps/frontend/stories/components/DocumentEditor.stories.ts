import type { Meta, StoryObj } from '@storybook/vue3-vite';
import { expect, waitFor, within } from 'storybook/test';
import { Awareness } from 'y-protocols/awareness';
import * as Y from 'yjs';

import DocumentEditor from '@/components/documents/DocumentEditor.vue';
import { toInitialState } from '@/lib/documents/editor/codec';
import { htmlTheme } from '../html-theme';

/** ドキュメントの共同編集のエディタ。文書は手元の Y.Doc で、サーバーにはつながない */
const BODY = `# 設計メモ

共同編集のエディタ。**太字**・*斜体*・\`code\` と TASK-1 の参照。

- [ ] 未完了の項目
- [x] 完了した項目

> [!NOTE]
> アラートは閲覧と同じ見た目。

| 項目 | 値 |
| :- | -: |
| 上限 | 1 MiB |

\`\`\`ts
const answer = 42;
\`\`\`
`;

const TASKS = [
  {
    task_id: 't1',
    seq_key: 'TASK-1',
    title: '共同編集を入れる',
    source: 'body',
    project: { id: 'p', key: 'TASK', name: 'タスク管理', is_personal: false },
    status: { id: 's', name: '進行中', color: '#3b82f6' },
  },
];

function render(disabled = false) {
  return () => ({
    components: { DocumentEditor },
    setup() {
      const doc = new Y.Doc();
      Y.applyUpdate(doc, toInitialState(BODY));
      return { doc, awareness: new Awareness(doc), disabled, tasks: TASKS };
    },
    template: `<div class="max-w-3xl p-4"><DocumentEditor :doc="doc" :awareness="awareness" :user="{ name: '花子', color: '#ef4444' }" :disabled="disabled" :upload-file="undefined" tenant="acme" :tasks="tasks" /></div>`,
  });
}

const meta = {
  title: 'Documents/DocumentEditor',
  parameters: { a11y: { test: 'error' } },
} satisfies Meta;
export default meta;
type Story = StoryObj<typeof meta>;

export const Default: Story = {
  render: render(),
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    await waitFor(() => expect(canvas.getByRole('toolbar', { name: '書式' })).toBeVisible());
    await waitFor(() =>
      expect(canvasElement.querySelector('.doc-task-chip')?.textContent).toBe('共同編集を入れる'),
    );
  },
};

export const Light: Story = { render: render(), beforeEach: htmlTheme('light') };

export const Disabled: Story = {
  render: render(true),
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    await waitFor(() =>
      expect(canvasElement.querySelector('[data-document-editor]')).not.toBeNull(),
    );
    expect(canvas.queryByRole('toolbar')).toBeNull();
  },
};
