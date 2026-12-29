import type { Meta, StoryObj } from '@storybook/vue3-vite';
import { expect, within } from 'storybook/test';

import IntegrationCallbackErrors from '@/components/projects/IntegrationCallbackErrors.vue';

/** callback から、この理由で戻された状態にする。story の iframe のクエリ（id など）は残す */
function returnWith(key: 'github_error' | 'forgejo_error' | 'gitlab_error', reason: string) {
  return () => {
    const url = new URL(window.location.href);
    url.searchParams.set(key, reason);
    window.history.replaceState(window.history.state, '', url);
  };
}

function expectAlert(message: string): Story['play'] {
  return async ({ canvasElement }) => {
    await expect(within(canvasElement).findByRole('alert')).resolves.toHaveTextContent(message);
    // 読んだ理由は URL から落とす（リロードで蘇らない）
    await expect(window.location.search).not.toContain('_error');
  };
}

const meta = {
  title: 'Components/Projects/IntegrationCallbackErrors',
  component: IntegrationCallbackErrors,
  tags: ['autodocs'],
  parameters: {
    layout: 'padded',
    docs: {
      description: {
        component:
          '連携の callback が URL のクエリに付けた失敗の理由。プロジェクト設定のページの直下に置き、ページや連携状態を読み込めないときも出す。',
      },
    },
  },
} satisfies Meta<typeof IntegrationCallbackErrors>;

export default meta;
type Story = StoryObj<typeof meta>;

export const GithubAlreadyConnected: Story = {
  name: 'インストールから戻ったが別のホストと連携済み（解除を促す）',
  beforeEach: returnWith('github_error', 'integration_already_connected'),
  play: expectAlert(
    'このプロジェクトはすでに連携しています。別のホストと連携している場合は、先にその連携を解除してください。',
  ),
};

export const ForgejoInternalError: Story = {
  name: 'Forgejo の認可から戻ったが内部の失敗で連携できない',
  beforeEach: returnWith('forgejo_error', 'internal_error'),
  play: expectAlert('連携の処理中にエラーが発生しました。時間をおいて、もう一度お試しください。'),
};

export const GitlabInternalError: Story = {
  name: 'GitLab の認可から戻ったが内部の失敗で連携できない',
  beforeEach: returnWith('gitlab_error', 'internal_error'),
  play: expectAlert('連携の処理中にエラーが発生しました。時間をおいて、もう一度お試しください。'),
};

export const GitlabForbidden: Story = {
  name: 'GitLab の認可の間に連携を変える権限を外された',
  beforeEach: returnWith('gitlab_error', 'forbidden'),
  play: expectAlert('この操作を行う権限がありません。プロジェクトの管理者に確認してください。'),
};
