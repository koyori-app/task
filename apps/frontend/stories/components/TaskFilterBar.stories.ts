import type { Meta, StoryObj } from '@storybook/vue3-vite';
import { expect, userEvent, within } from 'storybook/test';
import TaskFilterBar from '@/components/tasks/query/TaskFilterBar.vue';
const meta = {
  title: 'Components/TaskFilterBar',
  component: TaskFilterBar,
  args: {
    modelValue: '',
    statuses: [{ id: '1', name: 'In Progress' }],
    labels: [{ id: '1', name: '保留' }],
    members: [],
  },
  render: (args) => ({
    components: { TaskFilterBar },
    setup: () => ({ args }),
    template: '<TaskFilterBar v-bind="args" @update:model-value="args.modelValue=$event"/>',
  }),
} satisfies Meta<typeof TaskFilterBar>;
export default meta;
type Story = StoryObj<typeof meta>;
export const Default: Story = {};
export const Active: Story = { args: { modelValue: 'status:"In Progress" -label:保留' } };
/** 一覧の既定（-is:blocked）。「その他」は「以外」を付けずに「着手できる」と出す */
export const HidingBlocked: Story = {
  args: { modelValue: '-is:blocked' },
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    const other = canvas.getByRole('button', { name: /その他: 着手できる/ });
    await userEvent.click(other);
    const menu = within(document.body);
    await expect(await menu.findByRole('menuitemcheckbox', { name: '着手できる' })).toHaveAttribute(
      'aria-checked',
      'true',
    );
    await expect(menu.getByText('ブロック関係')).toBeInTheDocument();
    // ブロック中へ切り替えると -is:blocked を外す
    await userEvent.click(menu.getByRole('menuitemcheckbox', { name: 'ブロック中' }));
    await expect(canvas.getByRole('button', { name: /その他: ブロック中/ })).toBeInTheDocument();
  },
};
/** 「作成のしかた」の段。自動で作成を選ぶと is:automated、画面で作成・記録なしへ切り替えると -is:automated にする */
export const FilteringAutomated: Story = {
  args: { modelValue: 'is:automated' },
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    await userEvent.click(canvas.getByRole('button', { name: /その他: 自動で作成/ }));
    const menu = within(document.body);
    await expect(await menu.findByRole('menuitemcheckbox', { name: '自動で作成' })).toHaveAttribute(
      'aria-checked',
      'true',
    );
    await expect(menu.getByText('作成のしかた')).toBeInTheDocument();
    await userEvent.click(menu.getByRole('menuitemcheckbox', { name: '画面で作成・記録なし' }));
    await expect(
      canvas.getByRole('button', { name: /その他: 画面で作成・記録なし/ }),
    ).toBeInTheDocument();
  },
};
