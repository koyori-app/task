import type { Meta, StoryObj } from '@storybook/vue3-vite';
import { expect, fn, userEvent, waitFor, within } from 'storybook/test';
import { provide } from 'vue';
import { QueryClient, VUE_QUERY_CLIENT } from '@tanstack/vue-query';

import IntegrationsSection from '@/components/projects/IntegrationsSection.vue';
import {
  forgetAuthorizeToken,
  forgetForgejoSelectToken,
  forgetGitlabSelectToken,
  forgetSelectToken,
} from '@/lib/github-select-token';

const TENANT_UUID = '11111111-1111-1111-1111-111111111111';
const PROJECT_UUID = '00000000-0000-4000-8000-000000000010';

const connectedIntegration = {
  connected: true,
  repo_owner: 'koyori-app',
  repo_name: 'koyori',
  connected_at: '2026-07-01T09:00:00Z',
  can_manage: true,
};

const notConnectedIntegration = {
  connected: false,
  repo_owner: null,
  repo_name: null,
  connected_at: null,
  can_manage: true,
};

const jsonResponse = (data: unknown, status = 200) =>
  new Response(JSON.stringify(data), {
    status,
    headers: { 'Content-Type': 'application/json' },
  });

type MockOptions = {
  connected?: boolean;
  failIntegration?: boolean;
  /** false にすると、連携を変えられない人（閲覧だけ）として返す */
  canManage?: boolean;
  /** GitHub のユーザー認可から戻った状態にする（認可トークンをフラグメントで渡す） */
  authorized?: boolean;
  /** POST /github/authorized-installations/select を、この本文の 403 で失敗させる */
  authorizedSelectForbidden?: string;
  /** GitHub のインストールの callback から、この理由（`github_error`）で戻された状態にする */
  callbackError?: string;
  /** Forgejo の認可の callback から、この理由（`forgejo_error`）で戻された状態にする */
  forgejoCallbackError?: string;
  /** GitLab の認可の callback から、この理由（`gitlab_error`）で戻された状態にする */
  gitlabCallbackError?: string;
  /** Forgejo の連携の状態。省略時は Forgejo を設定していない環境（404） */
  forgejo?: 'connected' | 'not-connected';
  /** Forgejo の認可から戻った状態にする（選択トークンをフラグメントで渡す） */
  forgejoSelect?: boolean;
  /** POST /forgejo/connect を、この本文の 409 で失敗させる */
  forgejoConnectConflict?: string;
  /** GitLab の連携の状態。省略時は GitLab を設定していない環境（404） */
  gitlab?: 'connected' | 'not-connected';
  /** GitLab の認可から戻った状態にする（選択トークンをフラグメントで渡す） */
  gitlabSelect?: boolean;
  /** POST /gitlab/connect を、この本文の 409 で失敗させる */
  gitlabConnectConflict?: string;
};

const FORGEJO_URL = 'https://code.example.org';
const GITLAB_URL = 'https://gitlab.example.org';

const AUTHORIZE_TOKEN = 'story-authorize-token';
const authorizedInstallations = [
  { candidate_id: '00000000-0000-4000-8000-0000000000b1', account_login: 'koyori-app' },
  { candidate_id: '00000000-0000-4000-8000-0000000000b2', account_login: 'acme-org' },
];

let fetchSpy: ReturnType<typeof fn> | null = null;

function mockFetch(options: MockOptions = {}) {
  return () => {
    const original = globalThis.fetch;
    let connected = options.connected ?? false;
    let forgejoConnected = options.forgejo === 'connected';
    let gitlabConnected = options.gitlab === 'connected';
    if (options.gitlabSelect) {
      window.history.replaceState(window.history.state, '', '#gitlab_select=story-gitlab-token');
    }
    if (options.forgejoSelect) {
      window.history.replaceState(window.history.state, '', '#forgejo_select=story-forgejo-token');
    }
    for (const [key, reason] of [
      ['github_error', options.callbackError],
      ['forgejo_error', options.forgejoCallbackError],
      ['gitlab_error', options.gitlabCallbackError],
    ] as const) {
      if (!reason) continue;
      // story の iframe のクエリ（id など）は残し、失敗の理由だけを足す
      const url = new URL(window.location.href);
      url.searchParams.set(key, reason);
      window.history.replaceState(window.history.state, '', url);
    }
    if (options.authorized) {
      // callback はトークンをフラグメントで返す。セクションがマウント時に退避して URL から落とす。
      window.history.replaceState(
        window.history.state,
        '',
        `#github_installations=${AUTHORIZE_TOKEN}`,
      );
    }
    fetchSpy = fn().mockImplementation(async (req: Request | string) => {
      const url = typeof req === 'string' ? req : req.url;
      const method = typeof req === 'string' ? 'GET' : req.method;
      const pathname = new URL(url, 'http://localhost').pathname;
      if (method === 'POST' && pathname.endsWith('/github/import')) {
        return new Response(null, { status: 202 });
      }
      if (pathname.endsWith('/github/integration')) {
        if (method === 'DELETE') {
          connected = false;
          return new Response(null, { status: 204 });
        }
        if (options.failIntegration) return jsonResponse({ message: 'error' }, 500);
        return jsonResponse({
          ...(connected ? connectedIntegration : notConnectedIntegration),
          can_manage: options.canManage ?? true,
        });
      }
      if (method === 'GET' && pathname.endsWith('/github/installations')) {
        return jsonResponse({ installations: [] });
      }
      if (method === 'GET' && pathname.endsWith('/github/authorized-installations')) {
        return jsonResponse({ installations: authorizedInstallations });
      }
      if (method === 'POST' && pathname.endsWith('/github/authorized-installations/select')) {
        if (options.authorizedSelectForbidden)
          return jsonResponse({ message: options.authorizedSelectForbidden }, 403);
        return jsonResponse({ select_token: 'story-select-token' });
      }
      if (method === 'GET' && pathname.endsWith('/github/repositories')) {
        return jsonResponse({
          repositories: [
            { owner: 'acme-org', name: 'backend' },
            { owner: 'acme-org', name: 'frontend' },
          ],
        });
      }
      if (options.forgejo && pathname.endsWith('/forgejo/integration')) {
        if (method === 'DELETE') {
          forgejoConnected = false;
          return new Response(null, { status: 204 });
        }
        return jsonResponse({
          connected: forgejoConnected,
          host_url: forgejoConnected ? FORGEJO_URL : null,
          repo_owner: forgejoConnected ? 'koyori-app' : null,
          repo_name: forgejoConnected ? 'task' : null,
          connected_at: forgejoConnected ? '2026-12-01T09:00:00Z' : null,
          can_manage: options.canManage ?? true,
          instances: [FORGEJO_URL],
        });
      }
      if (options.forgejo && method === 'GET' && pathname.endsWith('/forgejo/repositories')) {
        return jsonResponse({
          repositories: [
            { owner: 'koyori-app', name: 'task' },
            { owner: 'koyori-app', name: 'ui' },
          ],
        });
      }
      if (options.forgejo && method === 'POST' && pathname.endsWith('/forgejo/connect')) {
        if (options.forgejoConnectConflict)
          return jsonResponse({ message: options.forgejoConnectConflict }, 409);
        forgejoConnected = true;
        return new Response(null, { status: 204 });
      }
      if (options.gitlab && pathname.endsWith('/gitlab/integration')) {
        if (method === 'DELETE') {
          gitlabConnected = false;
          return jsonResponse({ webhook_removed: true });
        }
        return jsonResponse({
          connected: gitlabConnected,
          host_url: gitlabConnected ? GITLAB_URL : null,
          repo_owner: gitlabConnected ? 'koyori-app/platform' : null,
          repo_name: gitlabConnected ? 'task' : null,
          connected_at: gitlabConnected ? '2026-12-01T09:00:00Z' : null,
          can_manage: options.canManage ?? true,
          instances: [GITLAB_URL],
        });
      }
      if (options.gitlab && method === 'GET' && pathname.endsWith('/gitlab/projects')) {
        return jsonResponse({
          projects: [
            { id: 11, owner: 'koyori-app/platform', name: 'task' },
            { id: 12, owner: 'koyori-app', name: 'ui' },
          ],
        });
      }
      if (options.gitlab && method === 'POST' && pathname.endsWith('/gitlab/connect')) {
        if (options.gitlabConnectConflict)
          return jsonResponse({ message: options.gitlabConnectConflict }, 409);
        gitlabConnected = true;
        return new Response(null, { status: 204 });
      }
      return jsonResponse({ message: 'not-found' }, 404);
    });
    globalThis.fetch = fetchSpy;
    return () => {
      globalThis.fetch = original;
      fetchSpy = null;
      // トークンはタブ内に退避されるので、次のストーリーへ持ち越さない
      forgetAuthorizeToken(PROJECT_UUID);
      forgetSelectToken(PROJECT_UUID);
      forgetForgejoSelectToken(PROJECT_UUID);
      forgetGitlabSelectToken(PROJECT_UUID);
    };
  };
}

function storyDecorator() {
  return () => ({
    setup() {
      const queryClient = new QueryClient({
        defaultOptions: {
          queries: { retry: false, gcTime: 0, staleTime: 0 },
          mutations: { retry: false },
        },
      });
      provide(VUE_QUERY_CLIENT, queryClient);
    },
    template: '<story />',
  });
}

const meta = {
  title: 'Components/Projects/IntegrationsSection',
  component: IntegrationsSection,
  tags: ['autodocs'],
  parameters: {
    layout: 'padded',
    docs: {
      description: {
        component:
          'プロジェクト設定の連携セクション。GitHub 連携の状態表示・解除・Issue の取り込み開始を fetch モックで検証。' +
          'GitHub へ進むボタン（インストール・ユーザー認可）は外部 URL へ実遷移するため story では押さず、ユニットテストで担保。' +
          'Forgejo のカードは、Forgejo を設定した環境（GET /forgejo/integration が 404 でない）でだけ出る。' +
          'GitLab のカードも同じく、GitLab を設定した環境（GET /gitlab/integration が 404 でない）でだけ出る。' +
          'Slack / Figma カードは API 実装後に追加予定。',
      },
    },
  },
  decorators: [storyDecorator()],
  args: {
    tenantId: TENANT_UUID,
    projectId: PROJECT_UUID,
  },
} satisfies Meta<typeof IntegrationsSection>;

export default meta;
type Story = StoryObj<typeof meta>;

export const NotConnected: Story = {
  name: '未連携（連携するボタン表示）',
  beforeEach: mockFetch(),
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    await expect(canvas.findByRole('heading', { name: '連携' })).resolves.toBeInTheDocument();
    await expect(canvas.findByText('GitHub')).resolves.toBeInTheDocument();
    await expect(
      canvas.findByText('コミットや Pull Request をタスクに紐付けます。'),
    ).resolves.toBeInTheDocument();
    await expect(canvas.findByRole('button', { name: '連携する' })).resolves.toBeInTheDocument();
    await expect(canvas.queryByText(/Slack|Figma/)).not.toBeInTheDocument();
  },
};

export const AccountCandidates: Story = {
  name: '候補のパネル（追加と、インストール済みの確認の 2 つの入口）',
  beforeEach: mockFetch(),
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    const user = userEvent.setup();

    await user.click(await canvas.findByRole('button', { name: '連携する' }));

    await expect(
      canvas.findByText('利用中の GitHub アカウント・組織はありません。'),
    ).resolves.toBeInTheDocument();
    await expect(
      canvas.findByText(/他のテナントで連携済みのアカウント・組織は、GitHub/),
    ).resolves.toBeInTheDocument();
    await expect(
      canvas.findByRole('button', { name: '別の GitHub アカウント・組織を追加' }),
    ).resolves.toBeInTheDocument();
    await expect(
      canvas.findByRole('button', { name: 'インストール済みのアカウント・組織を GitHub で確認' }),
    ).resolves.toBeInTheDocument();
  },
};

export const AuthorizedInstallations: Story = {
  name: 'GitHub で確認したアカウント・組織（認可から戻った直後）',
  beforeEach: mockFetch({ authorized: true }),
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    const user = userEvent.setup();

    await expect(
      canvas.findByText('GitHub で確認したアカウント・組織'),
    ).resolves.toBeInTheDocument();
    await expect(canvas.findByText('koyori-app')).resolves.toBeInTheDocument();
    await expect(canvas.findByText('acme-org')).resolves.toBeInTheDocument();
    // トークンはヘッダーで送り、URL からは落とす
    const list = (fetchSpy!.mock.calls as [Request | string][])
      .map(([req]) => req)
      .filter((req): req is Request => typeof req !== 'string')
      .find((req) => req.url.endsWith('/github/authorized-installations'));
    await expect(list!.headers.get('X-Github-Authorize-Token')).toBe(AUTHORIZE_TOKEN);
    await expect(window.location.hash).toBe('');

    // 選ぶと、既存のリポジトリ選択へ進む
    await user.click(canvas.getAllByRole('button', { name: 'これを使う' })[1]!);
    await expect(canvas.findByText('連携するリポジトリを選択')).resolves.toBeInTheDocument();
    await expect(canvas.findByText('acme-org/backend')).resolves.toBeInTheDocument();
  },
};

export const AuthorizedAdminRequired: Story = {
  name: 'GitHub で確認したアカウント・組織（管理者権限が足りない）',
  beforeEach: mockFetch({
    authorized: true,
    authorizedSelectForbidden: 'github-installation-admin-required',
  }),
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    const user = userEvent.setup();

    await user.click((await canvas.findAllByRole('button', { name: 'これを使う' }))[0]!);

    await expect(
      canvas.findByText(/GitHub App が見えるすべてのリポジトリの管理者権限が必要です/),
    ).resolves.toBeInTheDocument();
    // 候補は残り、別のものを選べる
    await expect(canvas.getAllByRole('button', { name: 'これを使う' })).toHaveLength(2);
    await expect(canvas.queryByText('連携するリポジトリを選択')).not.toBeInTheDocument();
  },
};

export const Connected: Story = {
  name: '連携済み（リポジトリ名と解除ボタン表示）',
  beforeEach: mockFetch({ connected: true }),
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    await expect(canvas.findByText('koyori-app/koyori')).resolves.toBeInTheDocument();
    await expect(canvas.findByRole('button', { name: '連携を解除' })).resolves.toBeInTheDocument();
    await expect(canvas.queryByRole('button', { name: '連携する' })).not.toBeInTheDocument();
  },
};

export const ConnectedAuthorizedInstallations: Story = {
  name: '連携済み・GitHub で確認したアカウント・組織（認可から戻った直後）',
  beforeEach: mockFetch({ connected: true, authorized: true }),
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    const user = userEvent.setup();

    await expect(canvas.findByText('koyori-app/koyori')).resolves.toBeInTheDocument();
    await expect(
      canvas.findByText('GitHub で確認したアカウント・組織'),
    ).resolves.toBeInTheDocument();

    // 選ぶと、連携先を選び直すリポジトリ選択へ進む
    await user.click((await canvas.findAllByRole('button', { name: 'これを使う' }))[0]!);
    await expect(canvas.findByText('acme-org/backend')).resolves.toBeInTheDocument();
  },
};

const READ_ONLY_REASON =
  '連携の設定を変えられるのは、テナントのオーナーと Admin、プロジェクトの Admin です。';

export const ReadOnlyConnected: Story = {
  name: '連携済み・変えられない人（ボタンは disabled、理由を表示）',
  beforeEach: mockFetch({ connected: true, canManage: false }),
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    await expect(canvas.findByText('koyori-app/koyori')).resolves.toBeInTheDocument();
    await expect(canvas.getByRole('button', { name: 'Issue を取り込む' })).toBeDisabled();
    await expect(canvas.getByRole('button', { name: '連携を解除' })).toBeDisabled();
    await expect(canvas.getByText(READ_ONLY_REASON)).toBeInTheDocument();
  },
};

export const ReadOnlyNotConnected: Story = {
  name: '未連携・変えられない人（「連携する」は disabled、理由を表示）',
  beforeEach: mockFetch({ connected: false, canManage: false }),
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    await expect(canvas.findByRole('button', { name: '連携する' })).resolves.toBeDisabled();
    await expect(canvas.getByText(READ_ONLY_REASON)).toBeInTheDocument();
  },
};

export const DisconnectFlow: Story = {
  name: '解除フロー（確認ダイアログ → DELETE → 未連携表示）',
  beforeEach: mockFetch({ connected: true }),
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    const page = within(canvasElement.ownerDocument.body);
    const user = userEvent.setup();

    await user.click(await canvas.findByRole('button', { name: '連携を解除' }));
    await expect(page.findByText('GitHub 連携を解除しますか？')).resolves.toBeInTheDocument();
    await user.click(page.getByRole('button', { name: '解除する' }));

    await waitFor(async () => {
      const del = (fetchSpy!.mock.calls as [Request | string][])
        .map(([req]) => req)
        .filter((req): req is Request => typeof req !== 'string')
        .find((req) => req.method === 'DELETE');
      await expect(del).toBeTruthy();
      await expect(del!.url).toContain(
        `/tenants/${TENANT_UUID}/projects/${PROJECT_UUID}/github/integration`,
      );
    });
    // 再取得後は未連携カードに戻る
    await expect(canvas.findByRole('button', { name: '連携する' })).resolves.toBeInTheDocument();
  },
};

export const ImportIssues: Story = {
  name: 'Issue 取り込み（POST /github/import → 開始メッセージ）',
  beforeEach: mockFetch({ connected: true }),
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    const user = userEvent.setup();

    await user.click(await canvas.findByRole('button', { name: 'Issue を取り込む' }));

    await waitFor(async () => {
      const post = (fetchSpy!.mock.calls as [Request | string][])
        .map(([req]) => req)
        .filter((req): req is Request => typeof req !== 'string')
        .find((req) => req.url.includes('/github/import'));
      await expect(post).toBeTruthy();
      await expect(post!.url).toContain(
        `/tenants/${TENANT_UUID}/projects/${PROJECT_UUID}/github/import`,
      );
    });
    await expect(canvas.findByText(/Issue の取り込みを開始しました/)).resolves.toBeInTheDocument();
  },
};

export const LoadError: Story = {
  name: '状態取得エラー（再試行ボタン表示）',
  beforeEach: mockFetch({ failIntegration: true }),
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    await expect(canvas.findByText('連携状態を取得できませんでした')).resolves.toBeInTheDocument();
    await expect(canvas.findByRole('button', { name: '再試行' })).resolves.toBeInTheDocument();
  },
};

export const CallbackIntegrationAlreadyConnected: Story = {
  name: 'インストールから戻ったが別のホストと連携済み（解除を促す）',
  beforeEach: mockFetch({ callbackError: 'integration_already_connected' }),
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    await expect(canvas.findByRole('alert')).resolves.toHaveTextContent(
      'このプロジェクトはすでに連携しています。別のホストと連携している場合は、先にその連携を解除してください。',
    );
    // 読んだ理由は URL から落とす（リロードで蘇らない）
    await expect(window.location.search).not.toContain('github_error');
  },
};

export const ForgejoNotConnected: Story = {
  name: 'Forgejo を設定した環境（GitHub と Forgejo のカード）',
  beforeEach: mockFetch({ forgejo: 'not-connected' }),
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    await expect(canvas.findByText('Forgejo')).resolves.toBeInTheDocument();
    await waitFor(async () => {
      await expect(canvas.getAllByRole('button', { name: '連携する' })).toHaveLength(2);
    });
  },
};

export const ForgejoCallbackInternalError: Story = {
  name: 'Forgejo の認可から戻ったが内部の失敗で連携できない',
  beforeEach: mockFetch({ forgejo: 'not-connected', forgejoCallbackError: 'internal_error' }),
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    await expect(canvas.findByRole('alert')).resolves.toHaveTextContent(
      '連携の処理中にエラーが発生しました。時間をおいて、もう一度お試しください。',
    );
    await expect(window.location.search).not.toContain('forgejo_error');
  },
};

export const ForgejoSelectRepository: Story = {
  name: 'Forgejo のリポジトリの選択（認可から戻った直後）',
  beforeEach: mockFetch({ forgejo: 'not-connected', forgejoSelect: true }),
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    const user = userEvent.setup();
    await expect(
      canvas.findByText('連携する Forgejo のリポジトリを選択'),
    ).resolves.toBeInTheDocument();
    await expect(canvas.findByText('koyori-app/task')).resolves.toBeInTheDocument();

    await user.click(canvas.getAllByRole('button', { name: '選択' })[0]!);
    await expect(
      canvas.findByText(`${FORGEJO_URL}/koyori-app/task`, { exact: false }),
    ).resolves.toBeInTheDocument();
  },
};

export const ForgejoBotAccessMissing: Story = {
  name: 'Forgejo の Bot が書き込めないリポジトリ（招待の案内）',
  beforeEach: mockFetch({
    forgejo: 'not-connected',
    forgejoSelect: true,
    forgejoConnectConflict: 'forgejo-bot-access-missing',
  }),
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    const user = userEvent.setup();
    await canvas.findByText('koyori-app/task');
    await user.click(canvas.getAllByRole('button', { name: '選択' })[0]!);
    await expect(
      canvas.findByText(/Bot アカウントをこのリポジトリに書き込み権限で招いて/),
    ).resolves.toBeInTheDocument();
  },
};

export const ForgejoConnected: Story = {
  name: 'Forgejo と連携中（GitHub の「連携する」は押せない・Issue を取り込める）',
  beforeEach: mockFetch({ forgejo: 'connected' }),
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    await expect(
      canvas.findByText(/Forgejo と連携中です。GitHub に切り替えるには/),
    ).resolves.toBeInTheDocument();
    await expect(canvas.getByRole('button', { name: '連携する' })).toBeDisabled();
    await expect(canvas.getByRole('button', { name: '連携を解除' })).toBeEnabled();
    await expect(canvas.getByRole('button', { name: 'Issue を取り込む' })).toBeEnabled();
  },
};

export const ForgejoDisconnectDialog: Story = {
  name: 'Forgejo の解除ダイアログ（Webhook が残りうる旨）',
  beforeEach: mockFetch({ forgejo: 'connected' }),
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    const page = within(canvasElement.ownerDocument.body);
    const user = userEvent.setup();
    await user.click(await canvas.findByRole('button', { name: '連携を解除' }));
    await expect(page.findByText('Forgejo 連携を解除しますか？')).resolves.toBeInTheDocument();
    await expect(
      page.findByText(/Forgejo 側に Webhook が残ることがあります/),
    ).resolves.toBeInTheDocument();
  },
};

export const GitlabCallbackInternalError: Story = {
  name: 'GitLab の認可から戻ったが内部の失敗で連携できない',
  beforeEach: mockFetch({ gitlab: 'not-connected', gitlabCallbackError: 'internal_error' }),
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    await expect(canvas.findByRole('alert')).resolves.toHaveTextContent(
      '連携の処理中にエラーが発生しました。時間をおいて、もう一度お試しください。',
    );
    await expect(window.location.search).not.toContain('gitlab_error');
  },
};

export const GitlabCallbackForbidden: Story = {
  name: 'GitLab の認可の間に連携を変える権限を外された',
  beforeEach: mockFetch({ gitlab: 'not-connected', gitlabCallbackError: 'forbidden' }),
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    await expect(canvas.findByRole('alert')).resolves.toHaveTextContent(
      'この操作を行う権限がありません。プロジェクトの管理者に確認してください。',
    );
    await expect(window.location.search).not.toContain('gitlab_error');
  },
};

export const GitlabNotConnected: Story = {
  name: 'GitLab を設定した環境（GitHub と GitLab のカード）',
  beforeEach: mockFetch({ gitlab: 'not-connected' }),
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    await expect(canvas.findByText('GitLab')).resolves.toBeInTheDocument();
    await waitFor(async () => {
      await expect(canvas.getAllByRole('button', { name: '連携する' })).toHaveLength(2);
    });
  },
};

export const GitlabSelectProject: Story = {
  name: 'GitLab のプロジェクトの選択（認可から戻った直後・入れ子の group）',
  beforeEach: mockFetch({ gitlab: 'not-connected', gitlabSelect: true }),
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    const user = userEvent.setup();
    await expect(
      canvas.findByText('連携する GitLab のプロジェクトを選択'),
    ).resolves.toBeInTheDocument();
    await expect(canvas.findByText('koyori-app/platform/task')).resolves.toBeInTheDocument();

    await user.click(canvas.getAllByRole('button', { name: '選択' })[0]!);
    await expect(
      canvas.findByText(`${GITLAB_URL}/koyori-app/platform/task`, { exact: false }),
    ).resolves.toBeInTheDocument();
  },
};

export const GitlabBotAccessMissing: Story = {
  name: 'GitLab の bot が書き込めないプロジェクト（招待の案内）',
  beforeEach: mockFetch({
    gitlab: 'not-connected',
    gitlabSelect: true,
    gitlabConnectConflict: 'gitlab-bot-access-missing',
  }),
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    const user = userEvent.setup();
    await canvas.findByText('koyori-app/platform/task');
    await user.click(canvas.getAllByRole('button', { name: '選択' })[0]!);
    await expect(canvas.findByText(/Developer 以上の役で招いてから/)).resolves.toBeInTheDocument();
  },
};

export const GitlabConnected: Story = {
  name: 'GitLab と連携中（GitHub の「連携する」は押せない）',
  beforeEach: mockFetch({ gitlab: 'connected' }),
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    await expect(
      canvas.findByText(/GitLab と連携中です。GitHub に切り替えるには/),
    ).resolves.toBeInTheDocument();
    await expect(canvas.getByRole('button', { name: '連携する' })).toBeDisabled();
    await expect(canvas.getByRole('button', { name: '連携を解除' })).toBeEnabled();
  },
};

export const GitlabDisconnectDialog: Story = {
  name: 'GitLab の解除ダイアログ（Webhook を消す旨）',
  beforeEach: mockFetch({ gitlab: 'connected' }),
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    const page = within(canvasElement.ownerDocument.body);
    const user = userEvent.setup();
    await user.click(await canvas.findByRole('button', { name: '連携を解除' }));
    await expect(page.findByText('GitLab 連携を解除しますか？')).resolves.toBeInTheDocument();
    await expect(
      page.findByText(/GitLab 側の Webhook は解除のときに消します/),
    ).resolves.toBeInTheDocument();
  },
};
