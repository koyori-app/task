import type { Meta, StoryObj } from '@storybook/vue3-vite';
import { expect, within } from 'storybook/test';
import { provide } from 'vue';
import { QueryClient, VUE_QUERY_CLIENT } from '@tanstack/vue-query';

import OAuthButtons from '@/components/auth/OAuthButtons.vue';

const entry = (provider: string, instanceUrl: string | null, displayName: string | null) => ({
  provider,
  connection_provider: provider,
  instance_url: instanceUrl,
  display_name: displayName,
  sign_in: true,
});

const providers = [
  entry('github', null, null),
  entry('gitlab', null, null),
  entry('gitlab_selfhosted', 'https://gitlab.example.com', '社内 GitLab'),
  entry('gitlab_selfhosted', 'https://gitlab.example.org', 'gitlab.example.org'),
  entry('forgejo', 'https://example.org/git', 'Koyori Forgejo'),
  entry('google', null, null),
  entry('oidc', null, null),
];

function mockProviders() {
  const original = globalThis.fetch;
  globalThis.fetch = (async (input: RequestInfo | URL, init?: RequestInit) => {
    const raw = input instanceof Request ? input.url : String(input);
    if (new URL(raw, location.href).pathname.endsWith('/v1/auth/oauth/providers')) {
      return new Response(JSON.stringify({ providers }), {
        headers: { 'Content-Type': 'application/json' },
      });
    }
    return original(input, init);
  }) as typeof fetch;
  return () => {
    globalThis.fetch = original;
  };
}

const meta = {
  title: 'Auth/OAuthButtons',
  component: OAuthButtons,
  parameters: { layout: 'centered' },
  beforeEach: mockProviders,
  decorators: [
    () => ({
      setup() {
        provide(
          VUE_QUERY_CLIENT,
          new QueryClient({ defaultOptions: { queries: { retry: false, gcTime: 0 } } }),
        );
      },
      template: '<div class="w-80"><story /></div>',
    }),
  ],
} satisfies Meta<typeof OAuthButtons>;

export default meta;
type Story = StoryObj<typeof meta>;

export const SelfHostedInstances: Story = {
  name: 'self-hosted の instance を表示名で並べる',
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    await expect(
      canvas.findByRole('button', { name: '社内 GitLab で続ける' }),
    ).resolves.toBeInTheDocument();
    await expect(
      canvas.getByRole('button', { name: 'Koyori Forgejo で続ける' }),
    ).toBeInTheDocument();
    await expect(canvas.queryByRole('textbox')).not.toBeInTheDocument();
  },
};
