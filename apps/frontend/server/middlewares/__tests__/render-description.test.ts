// @vitest-environment node
import { Elysia } from 'elysia';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

import {
  MAX_BATCH_ITEMS,
  MAX_DESCRIPTION_LENGTH,
  MAX_REQUEST_BODY_BYTES,
  renderDescriptionPlugin,
} from '../render-description';

const app = new Elysia().use(renderDescriptionPlugin);

const TASK_UUID = '00000000-0000-0000-0000-000000000042';
const TENANT = 'acme';

/**
 * 入口の認証確認（backend の `/v1/auth/me`）を差し替える。
 *
 * Cookie は毎回変える。プラグインは短時間だけ判定を覚えるので、
 * 同じ値を使い回すとテスト間で前の結果を引く。
 */
let authOk = true;
let cookieSeq = 0;
let authCalls: (string | null)[] = [];

beforeEach(() => {
  authOk = true;
  authCalls = [];
  vi.stubGlobal('fetch', async (input: string | URL | Request, init?: RequestInit) => {
    const url = String(input instanceof Request ? input.url : input);
    if (url.endsWith('/v1/auth/me')) {
      authCalls.push((init?.headers as Record<string, string> | undefined)?.cookie ?? null);
      return new Response(authOk ? '{"id":"user-1"}' : '{"message":"unauthorized"}', {
        status: authOk ? 200 : 401,
        headers: { 'Content-Type': 'application/json' },
      });
    }
    throw new Error(`unexpected fetch: ${url}`);
  });
});

afterEach(() => {
  vi.unstubAllGlobals();
});

function freshCookie() {
  cookieSeq += 1;
  return `session=test-session-${cookieSeq}`;
}

async function post(
  body: unknown,
  options: { cookie?: string | null; contentLength?: number } = {},
): Promise<Response> {
  const headers: Record<string, string> = { 'Content-Type': 'application/json' };
  const cookie = options.cookie === undefined ? freshCookie() : options.cookie;
  if (cookie) headers.cookie = cookie;
  const payload = JSON.stringify(body);
  // `new Request` は文字列本文でも content-length を付けない（付けるのは送信時の
  // fetch / HTTP サーバ側）。実際のリクエストに寄せるためここで宣言する
  headers['content-length'] =
    options.contentLength === undefined
      ? String(new TextEncoder().encode(payload).byteLength)
      : String(options.contentLength);
  return app.handle(
    new Request('http://localhost/internal/render-description', {
      method: 'POST',
      headers,
      body: payload,
    }),
  );
}

describe('POST /internal/render-description', () => {
  it('markdown を KFM の HTML にして返す', async () => {
    const response = await post({
      taskId: TASK_UUID,
      tenant: TENANT,
      description: '# 見出し\n\n- 箇条書き',
    });
    expect(response.status).toBe(200);

    const { html } = (await response.json()) as { html: string | null };
    // 素の markdown がそのまま出ていたのが直したい症状なので、記法が要素になっていることを見る
    expect(html).toContain('<h1');
    expect(html).toContain('<li>');
    expect(html).not.toContain('# 見出し');
  });

  it('脚注の id はタスク UUID で scope 化する（詳細ページと同じ組み立て）', async () => {
    const response = await post({
      taskId: TASK_UUID,
      tenant: TENANT,
      description: '本文[^1]\n\n[^1]: 注記',
    });

    const { html } = (await response.json()) as { html: string | null };
    // 同一ページに複数の KFM 断片が並んだときに id が衝突しないための scope
    expect(html).toContain(`user-content-task-${TASK_UUID}-`);
  });

  it('本文中の KEY-N を渡したテナントのタスク詳細へのリンクにする（詳細ページと同じ組み立て）', async () => {
    const response = await post({
      taskId: TASK_UUID,
      tenant: TENANT,
      description: 'TASK-58 の続き',
    });

    const { html } = (await response.json()) as { html: string | null };
    expect(html).toContain('class="kfm-task-ref"');
    expect(html).toContain('href="/acme/projects/TASK/tasks/TASK-58"');
  });

  it('いま入れる者の札を、渡したテナントのプロフィールへの link にする（詳細ページと同じ組み立て）', async () => {
    const member = '11111111-1111-4111-8111-111111111101';
    const outsider = '33333333-3333-4333-8333-333333333333';
    const response = await post({
      taskId: TASK_UUID,
      tenant: TENANT,
      description: `<@${member}> と <@${outsider}>`,
      mentions: {
        [member]: { status: 'member', name: '田中太郎' },
        [outsider]: { status: 'outside', name: 'プロジェクト外' },
      },
    });

    const { html } = (await response.json()) as { html: string | null };
    // 分割ビューの説明文はこの口で描く。全画面（+data.ts）と同じく札が link になること
    expect(html).toContain(`href="/acme/users/${member}"`);
    // 外れた者の札は link にしない
    expect(html).not.toContain(`/users/${outsider}`);
  });

  // 未指定は 422 にしない（ドキュメントは tenant を送らない。下の「tenant が無ければ」を参照）
  it('テナントが字種外なら描画せず 422', async () => {
    const response = await post({ taskId: TASK_UUID, tenant: 'acme/../x', description: 'TASK-58' });

    expect(response.status).toBe(422);
  });

  it('空の本文は描画せず null を返す', async () => {
    const response = await post({ taskId: TASK_UUID, tenant: TENANT, description: '' });

    expect(response.status).toBe(200);
    expect(await response.json()).toEqual({ html: null });
  });

  it('上限ちょうどの本文は描画する', async () => {
    const response = await post({
      taskId: TASK_UUID,
      tenant: TENANT,
      description: 'a'.repeat(MAX_DESCRIPTION_LENGTH),
    });

    const { html } = (await response.json()) as { html: string | null };
    expect(html).toContain('<p>');
  });

  it('scope と tenant を受け、本文の KEY-N をそのテナントのタスク詳細へのリンクにする', async () => {
    const response = await post({
      scope: 'doc-00000000-0000-0000-0000-000000000007',
      tenant: 'acme',
      description: 'ENG-42 を参照[^1]\n\n[^1]: 注記',
    });

    expect(response.status).toBe(200);
    const { html } = (await response.json()) as { html: string | null };
    expect(html).toContain('href="/acme/projects/ENG/tasks/ENG-42"');
    expect(html).toContain('user-content-doc-00000000-0000-0000-0000-000000000007-');
  });

  it('tenant が無ければ KEY-N はリンクにしない', async () => {
    const response = await post({ scope: 'doc-1', description: 'ENG-42 を参照' });

    const { html } = (await response.json()) as { html: string | null };
    expect(html).not.toContain('<a');
  });

  it.each([
    ['字種外', 'doc 1"><x'],
    ['空', ''],
    ['65 文字', 'a'.repeat(65)],
  ])('不正な scope（%s）は 400', async (_label, scope) => {
    const response = await post({ scope, description: '本文' });

    expect(response.status).toBe(400);
  });

  it('64 文字の scope は受ける', async () => {
    const response = await post({ scope: 'a'.repeat(64), description: '本文' });

    expect(response.status).toBe(200);
  });

  it('scope も taskId も無ければ 400', async () => {
    const response = await post({ description: '本文' });

    expect(response.status).toBe(400);
  });

  it('UUID でない taskId は受け付けない（scope の文字集合を壊さない）', async () => {
    const response = await post({ taskId: 'task-1 onerror=x', description: '本文' });

    expect(response.status).toBeGreaterThanOrEqual(400);
  });
});

// この Elysia はドメイン直下に出ているので、素のままだと誰でも
// remark / rehype / starry-night / sanitize の一式を SSR と同じイベントループで走らせられる。
// 呼ぶのはログイン済みの画面だけなので、入口で落とす
describe('POST /internal/render-description の入口', () => {
  it('Cookie が無ければ描画せず 401', async () => {
    const response = await post(
      { taskId: TASK_UUID, tenant: TENANT, description: '# 見出し' },
      { cookie: null },
    );

    expect(response.status).toBe(401);
    // backend へ問い合わせるまでもない
    expect(authCalls).toEqual([]);
  });

  it('ログインしていなければ 401', async () => {
    authOk = false;
    const response = await post({ taskId: TASK_UUID, tenant: TENANT, description: '# 見出し' });

    expect(response.status).toBe(401);
    expect(authCalls).toHaveLength(1);
  });

  // Cookie の有無で判定してはいけない: backend の axum_session は Persistent 既定で、
  // 未ログインの訪問者にも session Cookie を発行する
  it('Cookie があってもセッションを backend に確かめる', async () => {
    const cookie = freshCookie();
    await post({ taskId: TASK_UUID, tenant: TENANT, description: '本文' }, { cookie });

    expect(authCalls).toEqual([cookie]);
  });

  it('同じ Cookie の連続呼び出しでは確認を繰り返さない', async () => {
    const cookie = freshCookie();
    await post({ taskId: TASK_UUID, tenant: TENANT, description: '1 回目' }, { cookie });
    await post({ taskId: TASK_UUID, tenant: TENANT, description: '2 回目' }, { cookie });

    expect(authCalls).toHaveLength(1);
  });

  it('backend に届かないときは通さない', async () => {
    vi.stubGlobal('fetch', async () => {
      throw new Error('backend down');
    });

    const response = await post({ taskId: TASK_UUID, tenant: TENANT, description: '# 見出し' });

    expect(response.status).toBe(401);
  });

  it('content-length が上限を超えるリクエストは本文を読まずに 413', async () => {
    const response = await post(
      { taskId: TASK_UUID, tenant: TENANT, description: '本文' },
      { contentLength: MAX_REQUEST_BODY_BYTES + 1 },
    );

    expect(response.status).toBe(413);
    // 認証確認より前に落とす（大きい入力に backend への往復を足さない）
    expect(authCalls).toEqual([]);
  });

  // 本文が読めない形でも 413 になることで、「解析より前に落ちている」ことが分かる。
  // beforeHandle で見ると本文を読み終えたあとなので、ここは 422 になる
  it('本文を解析する前に 413 で落ちている', async () => {
    const response = await app.handle(
      new Request('http://localhost/internal/render-description', {
        method: 'POST',
        headers: {
          'Content-Type': 'application/json',
          cookie: freshCookie(),
          'content-length': String(MAX_REQUEST_BODY_BYTES + 1),
        },
        body: 'これは JSON ではない',
      }),
    );

    expect(response.status).toBe(413);
  });

  it('上限の範囲内なら content-length では落とさない', async () => {
    const response = await post(
      { taskId: TASK_UUID, tenant: TENANT, description: '本文' },
      { contentLength: MAX_REQUEST_BODY_BYTES },
    );

    expect(response.status).toBe(200);
  });

  // content-length が無いと Number(null) = 0 で門を素通りする。Transfer-Encoding:
  // chunked で宣言しなければ、本文は Bun の既定（128 MB）まで読まれてから
  // 認証確認へ進むことになり、「読まずに落とす」前提が外れる
  it('本文長を宣言しないリクエストは 411 で落とす', async () => {
    const response = await app.handle(
      new Request('http://localhost/internal/render-description', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json', cookie: freshCookie() },
        // ReadableStream の本文は Content-Length が付かない
        body: new ReadableStream<Uint8Array>({
          start(controller) {
            controller.enqueue(new TextEncoder().encode('{"taskId":"x","description":"y"}'));
            controller.close();
          },
        }),
        duplex: 'half',
      } as RequestInit & { duplex: 'half' }),
    );

    expect(response.status).toBe(411);
    // 本文も認証確認も走らせない
    expect(authCalls).toEqual([]);
  });

  it('content-length が数値でなければ 413', async () => {
    const response = await post(
      { taskId: TASK_UUID, tenant: TENANT, description: '本文' },
      { contentLength: Number.NaN },
    );

    expect(response.status).toBe(413);
    expect(authCalls).toEqual([]);
  });

  it('上限を超える本文は描画に到達しない', async () => {
    const response = await post({
      taskId: TASK_UUID,
      tenant: TENANT,
      description: 'a'.repeat(MAX_DESCRIPTION_LENGTH + 1),
    });

    // 呼び出し側は !response.ok を html: null に畳むので、表示は今と変わらない
    expect(response.ok).toBe(false);
    expect(response.status).toBeGreaterThanOrEqual(400);
  });
});

describe('POST /internal/render-description のまとめて描く形', () => {
  const ME = '11111111-1111-4111-8111-111111111111';
  const OTHER = '22222222-2222-4222-8222-222222222222';
  const item = (n: number, extra: Record<string, unknown> = {}) => ({
    description: `本文 ${n}[^1]\n\n[^1]: 注記`,
    scope: `comment-${n}`,
    profile: 'comment',
    ...extra,
  });
  const htmls = async (response: Response) =>
    ((await response.json()) as { items: { html: string | null }[] }).items.map((i) => i.html);

  it('入力と同じ順に、要素ごとの scope で描いて返す', async () => {
    const response = await post({ items: [item(1), item(2), item(3)] });

    expect(response.status).toBe(200);
    const [first, second, third] = await htmls(response);
    expect(first).toContain('本文 1');
    expect(first).toContain('user-content-comment-1-');
    expect(second).toContain('user-content-comment-2-');
    expect(third).toContain('user-content-comment-3-');
    expect(second).not.toContain('comment-1-');
  });

  it('要素ごとの表・本人・テナントを混ぜない', async () => {
    const body = `<@${ME}> <@${OTHER}> TASK-58`;
    const table = {
      [ME]: { status: 'member', name: '田中' },
      [OTHER]: { status: 'member', name: 'bob' },
    };
    const response = await post({
      items: [
        {
          description: body,
          scope: 'comment-a',
          profile: 'comment',
          mentions: table,
          currentUserId: ME,
          tenant: 'acme',
        },
        {
          description: body,
          scope: 'comment-b',
          profile: 'comment',
          mentions: table,
          currentUserId: OTHER,
          tenant: 'beta',
        },
        // 表を渡さない要素では印は札にならない
        { description: body, scope: 'comment-c', profile: 'comment' },
      ],
    });

    const [a, b, c] = await htmls(response);
    const self = (html: string | null) =>
      html?.match(/koyori-mention-self[^>]*>[^@]*@([^<]+)/)?.[1];
    expect(self(a)).toBe('田中');
    expect(self(b)).toBe('bob');
    expect(a).toContain('href="/acme/projects/TASK/tasks/TASK-58"');
    expect(a).toContain(`href="/acme/users/${ME}"`);
    expect(b).toContain('href="/beta/projects/TASK/tasks/TASK-58"');
    expect(b).not.toContain('/acme/');
    expect(c).not.toContain('koyori-mention');
    expect(c).not.toContain('kfm-task-ref');
  });

  it('comment profile は単一改行を <br> にする（説明文の既定 profile とは違う）', async () => {
    const response = await post({
      items: [
        item(1, { description: '一行目\n二行目' }),
        item(2, { description: '一行目\n二行目', profile: undefined }),
      ],
    });

    const [comment, description] = await htmls(response);
    expect(comment).toContain('<br>');
    expect(description).not.toContain('<br>');
  });

  it('空の本文と scope の不正な要素だけを null にし、他は描く', async () => {
    const response = await post({
      items: [
        item(1, { description: '' }),
        item(2, { scope: 'bad scope' }),
        item(3, { scope: 'a'.repeat(65) }),
        item(4),
      ],
    });

    expect(response.status).toBe(200);
    const result = await htmls(response);
    expect(result.slice(0, 3)).toEqual([null, null, null]);
    expect(result[3]).toContain('本文 4');
  });

  it(`${MAX_BATCH_ITEMS} 件までは描き、それを超えたら 422`, async () => {
    const ok = await post({ items: Array.from({ length: MAX_BATCH_ITEMS }, (_, n) => item(n)) });
    expect(ok.status).toBe(200);
    expect(await htmls(ok)).toHaveLength(MAX_BATCH_ITEMS);

    const over = await post({
      items: Array.from({ length: MAX_BATCH_ITEMS + 1 }, (_, n) => item(n)),
    });
    expect(over.status).toBe(422);
  });

  it('本文の合計が上限ちょうどなら描き、超えたら 413', async () => {
    const half = MAX_DESCRIPTION_LENGTH / 2;
    const ok = await post({
      items: [
        item(1, { description: 'a'.repeat(half) }),
        item(2, { description: 'b'.repeat(half) }),
      ],
    });
    expect(ok.status).toBe(200);

    const over = await post({
      items: [
        item(1, { description: 'a'.repeat(half) }),
        item(2, { description: 'b'.repeat(half + 1) }),
      ],
    });
    expect(over.status).toBe(413);
  });

  it('文字数は backend と同じく code point で数え、絵文字を 2 文字と数えない', async () => {
    // `**` の 4 文字と合わせて上限ちょうど。段落を分けない 1 行なので描画は軽い
    const body = `**${'😀'.repeat(MAX_DESCRIPTION_LENGTH - 4)}**`;
    const ok = await post({ items: [item(1, { description: body })] });
    expect(ok.status).toBe(200);
    expect((await htmls(ok))[0]).toContain('<strong>');

    const over = await post({ items: [item(1, { description: `${body}😀` })] });
    expect(over.status).toBe(413);
  });

  it('空の items は 422', async () => {
    expect((await post({ items: [] })).status).toBe(422);
  });

  it('本人の id が UUID でない・表の状態が範囲外なら 422（単発と同じ表の縛り）', async () => {
    expect((await post({ items: [item(1, { currentUserId: 'me' })] })).status).toBe(422);
    const table = (status: string) => ({ [ME]: { status, name: 'x' } });
    expect((await post({ items: [item(1, { mentions: table('admin') })] })).status).toBe(422);
    expect((await post({ items: [item(1, { mentions: table('member') })] })).status).toBe(200);
  });

  it('ログインしていなければ 401、宣言した長さが大きすぎれば 413', async () => {
    authOk = false;
    expect((await post({ items: [item(1)] })).status).toBe(401);
    authOk = true;
    expect(
      (await post({ items: [item(1)] }, { contentLength: MAX_REQUEST_BODY_BYTES + 1 })).status,
    ).toBe(413);
  });

  it('単発の形で本文が無ければ 422（items の形を足しても単発の必須は変わらない）', async () => {
    expect((await post({ scope: 'task-x' })).status).toBe(422);
  });
});
