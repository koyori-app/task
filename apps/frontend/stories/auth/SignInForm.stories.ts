import type { Meta, StoryObj } from '@storybook/vue3-vite';
import { signedOutFetch } from './signed-out-fetch';
import { provide } from 'vue';
import { QueryClient, VUE_QUERY_CLIENT } from '@tanstack/vue-query';
import SignInForm from '@/components/auth/SignInForm.vue';

const meta = {
  title: 'Auth/SignInForm',
  component: SignInForm,
  tags: ['autodocs'],
  // 開いた時の /me と OAuth の一覧を、ログインしていない利用者として答える（TASK-729）
  beforeEach: signedOutFetch,
  parameters: {
    docs: {
      description: {
        component: 'POST /v1/auth/login でサインインし、成功時に / へ遷移します。',
      },
    },
  },
  decorators: [
    // Shown bare, this padded story has no width context; production SignIn.vue wraps the
    // card in `w-full max-w-sm`. Without it, Storybook's embed-sizing autosize
    // (`#storybook-root > * { width: fit-content }`) lets the card stretch to full width.
    // Re-supply the width (24rem = max-w-sm) so the story renders as the production card.
    () => ({
      setup() {
        const queryClient = new QueryClient({
          defaultOptions: {
            queries: { retry: false, gcTime: 0, staleTime: 0 },
            mutations: { retry: false },
          },
        });
        provide(VUE_QUERY_CLIENT, queryClient);
      },
      template: '<div style="width: 24rem; max-width: 100%; margin-inline: auto;"><story /></div>',
    }),
  ],
} satisfies Meta<typeof SignInForm>;

export default meta;
type Story = StoryObj<typeof meta>;

export const Default: Story = {};
