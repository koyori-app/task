import type { Meta, StoryObj } from '@storybook/vue3-vite';
import { QueryClient, VUE_QUERY_CLIENT } from '@tanstack/vue-query';
import { createPinia, setActivePinia } from 'pinia';
import { expect, fn, userEvent, within } from 'storybook/test';
import { provide } from 'vue';
import CreateTenantDialog from '@/components/tenant-rail/CreateTenantDialog.vue';
import { useTenantStore } from '@/stores/tenant';

const createTenant = fn(async () => ({ display_id: 'acme' }));

const render =
  (action: typeof createTenant = createTenant) =>
  () => ({
    components: { CreateTenantDialog },
    setup() {
      setActivePinia(createPinia());
      const store = useTenantStore();
      store.createTenant = action as unknown as typeof store.createTenant;
      return {};
    },
    template: '<CreateTenantDialog :open="true" @update:open="() => {}" />',
  });

const meta = {
  title: 'Sidebar/CreateTenantDialog',
  component: CreateTenantDialog,
  parameters: { layout: 'fullscreen' },
  // テナントの store は一覧を QueryClient から読む
  decorators: [
    () => ({
      setup() {
        provide(VUE_QUERY_CLIENT, new QueryClient());
      },
      template: '<story />',
    }),
  ],
} satisfies Meta<typeof CreateTenantDialog>;

export default meta;
type Story = StoryObj;

export const Initial: Story = { render: render() };

export const Filled: Story = {
  render: render(),
  play: async ({ canvasElement }) => {
    const page = within(canvasElement.ownerDocument.body);
    await userEvent.type(page.getByLabelText('名前'), 'Acme Team');
    await expect(page.getByLabelText('表示ID')).toHaveValue('acme-team');
    await userEvent.type(page.getByLabelText('説明（任意）'), 'Product team');
  },
};

export const Submitting: Story = {
  render: render(fn(() => new Promise(() => {})) as typeof createTenant),
  play: async ({ canvasElement }) => {
    const page = within(canvasElement.ownerDocument.body);
    await userEvent.type(page.getByLabelText('名前'), 'Acme');
    await userEvent.click(page.getByRole('button', { name: '作成' }));
    await expect(page.getByRole('button', { name: '作成中…' })).toBeDisabled();
  },
};

export const ConflictError: Story = {
  render: render(
    fn(async () => {
      throw new Error('この表示IDはすでに使用されています');
    }) as typeof createTenant,
  ),
  play: async ({ canvasElement }) => {
    const page = within(canvasElement.ownerDocument.body);
    await userEvent.type(page.getByLabelText('名前'), 'Acme');
    await userEvent.click(page.getByRole('button', { name: '作成' }));
    await expect(await page.findByRole('alert')).toHaveTextContent(
      'この表示IDはすでに使用されています',
    );
  },
};

/** 上限を超えた名前と説明は、送らずに欄の下へ理由を出す */
export const TooLong: Story = {
  render: render(),
  play: async ({ canvasElement }) => {
    const page = within(canvasElement.ownerDocument.body);
    const user = userEvent.setup();
    await user.click(await page.findByLabelText('名前'));
    await user.paste('a'.repeat(256));
    await user.click(page.getByLabelText('説明（任意）'));
    await user.paste('あ'.repeat(10_001));
    await user.click(page.getByRole('button', { name: '作成' }));
    await expect(
      page.findByText('名前は 255 文字以内で入力してください'),
    ).resolves.toBeInTheDocument();
    await expect(page.getByText('説明は 10,000 文字以内で入力してください')).toBeInTheDocument();
  },
};
