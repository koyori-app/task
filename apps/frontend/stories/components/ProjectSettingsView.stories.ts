import type { Meta, StoryObj } from '@storybook/vue3-vite';
import { expect, fn, userEvent, waitFor, within } from 'storybook/test';
import { provide } from 'vue';
import { QueryClient, VUE_QUERY_CLIENT } from '@tanstack/vue-query';

import ProjectSettingsView from '@/components/projects/ProjectSettingsView.vue';
import type { components } from '@/generated/api';

const project: components['schemas']['ProjectResponse'] = {
  id: '00000000-0000-4000-8000-000000000010',
  tenant_id: '11111111-1111-1111-1111-111111111111',
  name: 'Team Alpha',
  description: 'Shared project',
  key: 'ALPHA',
  is_personal: false,
  inherit_tenant_members: true,
  auto_progress_on_done: false,
  icon_emoji: '🎨',
  icon_url: null,
  personal_owner_id: null,
};

const SWITCH = { name: '完了時に進捗を100%にする' };

let puts: Record<string, unknown>[] = [];

/** PUT は送られた値を混ぜたプロジェクトを返す */
function mockFetch() {
  puts = [];
  const original = globalThis.fetch;
  globalThis.fetch = fn().mockImplementation(async (req: Request) => {
    if (req.method !== 'PUT') return Response.json({ message: 'not-found' }, { status: 404 });
    const body = (await req.json()) as Record<string, unknown>;
    puts.push(body);
    return Response.json({ ...project, ...body });
  });
  return () => {
    globalThis.fetch = original;
  };
}

/** プロジェクト設定の一般の節。「完了時に進捗を100%にする」は、変えたときだけほかの項目と一緒に保存する。 */
const meta = {
  title: 'Components/Projects/ProjectSettingsView',
  component: ProjectSettingsView,
  parameters: { a11y: { test: 'error' } },
  args: { tenantId: project.tenant_id, tenantSlug: 'acme', project, canManage: true },
  beforeEach: mockFetch,
  decorators: [
    () => ({
      setup() {
        provide(
          VUE_QUERY_CLIENT,
          new QueryClient({ defaultOptions: { queries: { retry: false, gcTime: 0 } } }),
        );
      },
      template: '<div class="p-6"><story /></div>',
    }),
  ],
} satisfies Meta<typeof ProjectSettingsView>;

export default meta;
type Story = StoryObj<typeof meta>;

export const General: Story = {
  name: '一般（完了時の進捗をオンにして保存）',
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    const toggle = await canvas.findByRole('switch', SWITCH);
    await expect(toggle).toHaveAttribute('aria-checked', 'false');
    await userEvent.click(toggle);
    await userEvent.click(canvas.getByRole('button', { name: '変更を保存' }));
    await expect(canvas.findByText('変更を保存しました')).resolves.toBeInTheDocument();
    await waitFor(() => expect(toggle).toHaveAttribute('aria-checked', 'true'));
    await expect(puts).toEqual([
      { name: 'Team Alpha', description: 'Shared project', auto_progress_on_done: true },
    ]);
  },
};

export const AutoProgressOn: Story = {
  name: '一般（完了時の進捗がオン）',
  args: { project: { ...project, auto_progress_on_done: true } },
  play: async ({ canvasElement }) => {
    await expect(await within(canvasElement).findByRole('switch', SWITCH)).toBeChecked();
  },
};

export const ReadOnly: Story = {
  name: '一般（管理できない人は読み取りだけ）',
  args: { canManage: false, project: { ...project, auto_progress_on_done: true } },
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    await expect(canvas.getByText('オン')).toBeInTheDocument();
    await expect(canvas.queryByRole('switch')).toBeNull();
  },
};
