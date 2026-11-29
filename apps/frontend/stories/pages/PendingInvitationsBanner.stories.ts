import type { Meta, StoryObj } from '@storybook/vue3-vite';
import { QueryClient, VUE_QUERY_CLIENT } from '@tanstack/vue-query';
import { createPinia, setActivePinia } from 'pinia';
import { expect, userEvent, waitFor, within } from 'storybook/test';
import { provide } from 'vue';

import PendingInvitationsBanner from '@/components/tenants/PendingInvitationsBanner.vue';
import type { components } from '@/generated/api';
import { MY_INVITATIONS_PATH } from '@/lib/api-vue-query';

const invitation: components['schemas']['ReceivedTenantInvitationResponse'] = {
  id: '11111111-1111-4111-8111-111111111111',
  tenant_id: '22222222-2222-4222-8222-222222222222',
  tenant_name: 'プロダクト開発チーム',
  tenant_display_id: 'product-dev',
  tenant_icon_url: '',
  tenant_icon_emoji: '🛠',
  invited_by: 'rei.tanaka',
  role: 'Member',
  expires_at: '2999-01-08T00:00:00Z',
  created_at: '2999-01-01T00:00:00Z',
};

const meta = {
  title: 'Pages/PendingInvitationsBanner',
  component: PendingInvitationsBanner,
  decorators: [
    (story, context) => ({
      components: { story },
      setup() {
        setActivePinia(createPinia());
        const queryClient = new QueryClient();
        queryClient.setQueryData(
          ['get', MY_INVITATIONS_PATH],
          context.parameters.empty ? [] : [invitation],
        );
        provide(VUE_QUERY_CLIENT, queryClient);
      },
      template: '<story />',
    }),
  ],
} satisfies Meta<typeof PendingInvitationsBanner>;

export default meta;
type Story = StoryObj<typeof meta>;

export const Pending: Story = {};

export const Empty: Story = { parameters: { empty: true } };

export const ConfirmDecline: Story = {
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    await userEvent.click(await canvas.findByRole('button', { name: '辞退' }));
    await waitFor(async () => {
      await expect(canvas.getByRole('dialog', { name: '招待を辞退しますか？' })).toBeVisible();
    });
  },
};
