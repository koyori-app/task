/**
 * POST /internal/render-description — 説明本文の KFM 描画をサーバで行う口。
 *
 * 一覧の分割ビュー（右ペイン）は選択がクライアント操作なので、詳細ページのような
 * server data hook（`@taskId/+data.ts`）が選択中タスクに追従できない。KFM の描画を
 * クライアントへ載せると +417.5 KB になる（kfm-client-registry テスト参照）ため、
 * `/internal/password-strength` と同じ形でサーバへ本文を送り HTML だけを受け取る。
 *
 * 受けるのは `{ description, scope, tenant? }`。`scope` は断片ごとの決定的な識別子
 * （タスク説明は `task-<uuid>`、ドキュメントは `doc-<uuid>`）で、`tenant` は本文中の
 * `KEY-N` をリンクにするときの tenant display_id。旧形式の `{ description, taskId }` も当面受ける。
 *
 * コメントとレビューの指摘は、画面に並ぶ本文をまとめて `{ items: [...] }` で送る（TASK-650）。
 * 各要素は `{ description, scope, profile?, tenant?, mentions?, currentUserId? }` で、返すのは
 * 入力と同じ順の `{ items: [{ html }] }`。件数は {@link MAX_BATCH_ITEMS}、本文の合計は
 * {@link MAX_DESCRIPTION_LENGTH} 文字まで。超えた要求は 422 / 413 で、呼び出し側
 * （`useRenderedComment`）がこの上限とバイト数の上限の中に分けて送る。
 *
 * 入力は呼び出し側が既に持っている本文なので、この口は権限の境界を動かさない
 * （他人の本文を取得する手段にはならない。描画するのは送られてきた文字列だけ）。
 *
 * ただし描画そのものは CPU を使う（remark / rehype / starry-night / sanitize）。
 * この Elysia はドメイン直下に出ているので、素のままだと誰でも SSR と同じ
 * イベントループを削れる。呼ぶのはログイン済みの画面だけなので、入口で次の 2 つを見る:
 *
 * 1. `content-length` が明らかに大きいリクエストを読む前に 413 で落とす
 *    （`api-proxy.ts` の `rejectIfContentLengthTooLarge` と同じ流儀）
 * 2. backend にセッションを確かめ、ログインしていなければ 401
 *
 * **セッション Cookie の有無では判定しない。** backend の `axum_session` は
 * `SessionMode::Persistent` の既定で動いているため、未ログインの訪問者にも
 * `session` Cookie が発行される。有無だけを見ると、一度サイトを開くか
 * API を 1 回叩くだけで通ってしまう。
 *
 * 呼び出し側（`useRenderedDescription`）はどちらの拒否でもプレーン表示へ倒すが、
 * 畳み方は分けている。413 はその本文では何度試しても通らないので結果として覚え、
 * 401 は backend の一時的な不調でも出るので投げて再試行させる（成功として覚えると
 * プレーン表示に固定されてしまう）。
 */
import { Elysia, t } from 'elysia';

import { codePointLength } from '@/lib/code-points';

import { API_BASE } from '../api-base';
import { renderBatch, renderOne, SCOPE_RE, type RenderInput } from './render-batch';

/**
 * 本文長の上限。`@taskId/+data.ts` の MAX_DESCRIPTION_LENGTH と同じ値・同じ理由で、
 * 超過分は描画せず null を返して呼び出し側のプレーン表示へ倒す。
 * renderDescription の CPU も L1 キャッシュのメモリも本文長に比例するため、
 * 非有界の入力を描画へ入れない。
 */
export const MAX_DESCRIPTION_LENGTH = 65_536;

/**
 * 読む前に落とすリクエスト本文の上限。
 *
 * JSON のエスケープと multibyte を考えると本文長の数倍にはなるので、
 * 文字数の上限そのままでは正当なリクエストを弾いてしまう。余裕を持たせた上で、
 * Bun の既定（128 MB）をそのまま受けないための入口として使う。
 */
export const MAX_REQUEST_BODY_BYTES = MAX_DESCRIPTION_LENGTH * 8;

/** まとめて描く本文の件数の上限。本文の合計の上限（{@link MAX_DESCRIPTION_LENGTH}）と合わせて CPU を縛る。 */
export const MAX_BATCH_ITEMS = 32;

/** `/v1/auth/me` の結果を短時間だけ覚える。連続で開いたときに毎回問い合わせない。 */
const SESSION_CACHE_TTL_MS = 10_000;
const sessionCache = new Map<string, { authenticated: boolean; expiresAt: number }>();
/** 覚える件数の上限（無制限に持つと Cookie を変えるだけで膨らませられる）。 */
const SESSION_CACHE_MAX = 500;

function cacheSession(cookie: string, authenticated: boolean) {
  if (sessionCache.size >= SESSION_CACHE_MAX) sessionCache.clear();
  sessionCache.set(cookie, { authenticated, expiresAt: Date.now() + SESSION_CACHE_TTL_MS });
}

/**
 * backend にセッションを確かめる。
 *
 * 失敗（backend が落ちている等）は「認証できない」に倒す。ここで通してしまうと、
 * backend が不調なときだけ誰でも描画を走らせられることになる。
 */
async function isAuthenticated(cookie: string | null): Promise<boolean> {
  if (!cookie) return false;

  const cached = sessionCache.get(cookie);
  if (cached && cached.expiresAt > Date.now()) return cached.authenticated;

  try {
    const response = await fetch(`${API_BASE}/v1/auth/me`, {
      headers: { cookie },
      // 認証確認のために本体は要らない。SSR のイベントループを長く塞がない
      signal: AbortSignal.timeout(3_000),
    });
    const authenticated = response.ok;
    cacheSession(cookie, authenticated);
    return authenticated;
  } catch {
    return false;
  }
}

/** この口のパス。`onRequest` は routing より前に走るので、自分の宛先だけを見る。 */
const PATH = '/internal/render-description';

const tenantSchema = t.String({ pattern: '^[A-Za-z0-9][A-Za-z0-9-]{0,62}$' });

function mentionsSchema(withAvatar: boolean) {
  return t.Record(
    t.String({ format: 'uuid' }),
    t.Object({
      status: t.Union([t.Literal('member'), t.Literal('outside'), t.Literal('gone')]),
      name: t.Optional(t.Union([t.String({ maxLength: 200 }), t.Null()])),
      // コメントの表は札の画像も持つ。クライアントで描いていた時と同じ表を描画へ渡す
      ...(withAvatar
        ? { avatar_url: t.Optional(t.Union([t.String({ maxLength: 2048 }), t.Null()])) }
        : {}),
    }),
    { maxProperties: 200 },
  );
}

export const renderDescriptionPlugin = new Elysia()
  // content-length は routing・本文解析より前に見る。beforeHandle では本文を
  // 読み終えたあとになるので、大きいリクエストを読まずに落とす意味が無くなる
  .onRequest(({ request }) => {
    // onRequest は全リクエストを通るので、URL を組む前に安く外す（ページ表示は GET）
    if (request.method !== 'POST') return;
    if (new URL(request.url).pathname !== PATH) return;

    // ヘッダの有無を先に見る。`Number(null)` は 0 なので、まとめて数値にすると
    // 「宣言が無い」が「0 バイト」に化けて門を素通りする。宣言しないリクエスト
    // （Transfer-Encoding: chunked）は本文を Bun の既定（128 MB）まで読まれてから
    // 認証確認へ進むので、読まずに落とす前提が外れる。
    // api-proxy にはストリーム側の上限（limitReadableStream）が二枚目にあるが、
    // この口には無いので宣言を必須にする。呼び出し側（useRenderedDescription）は
    // 文字列本文なので fetch が必ず Content-Length を付ける
    const raw = request.headers.get('content-length');
    if (raw === null) {
      return new Response('Length Required', { status: 411 });
    }
    const contentLength = Number(raw);
    if (!Number.isFinite(contentLength) || contentLength > MAX_REQUEST_BODY_BYTES) {
      return new Response('Payload Too Large', { status: 413 });
    }
  })
  .post(
    PATH,
    async ({ body, status }) => {
      if (body.items) {
        // backend のコメントの上限（MAX_COMMENT_LEN）と同じく code point で数える
        const total = body.items.reduce((sum, item) => sum + codePointLength(item.description), 0);
        if (total > MAX_DESCRIPTION_LENGTH) return status(413, 'Payload Too Large');
        return { items: await renderBatch(body.items as RenderInput[]) };
      }

      const { description, tenant, mentions } = body;
      if (description === undefined) return status(422, 'Unprocessable Entity');
      // 旧い呼び出し元（taskId だけを送る）も当面受ける。組み立ては +data.ts と同じ
      const scope = body.scope ?? (body.taskId ? `task-${body.taskId}` : undefined);
      // scope は脚注 id の接頭辞になる。字種と長さはスキーマではなくここで見て 400 にする
      // （スキーマ違反は 422 になり、呼び出し側の「入力由来の拒否」と区別が付かない）
      if (!scope || !SCOPE_RE.test(scope)) return status(400, 'Bad Request');
      return { html: await renderOne({ description, scope, tenant, mentions }) };
    },
    {
      // ログインしていないリクエストは描画へ入れない
      beforeHandle: async ({ request, status }) => {
        if (!(await isAuthenticated(request.headers.get('cookie')))) {
          return status(401, 'Unauthorized');
        }
      },
      body: t.Object({
        scope: t.Optional(t.String()),
        // URL の tenant display_id。remark-kfm-task-ref の TENANT_RE と同じ字種で縛り、
        // 合わなければ 422（呼び出し側はプレーン表示へ畳む）。ドキュメントのように KEY-N を
        // リンクにしない呼び出し元は省略する
        tenant: t.Optional(tenantSchema),
        /** 旧形式。scope を送らない呼び出し元のために当面残す */
        taskId: t.Optional(t.String({ format: 'uuid' })),
        // 上限超過は描画へ入れない。スキーマで縛ると本文を読んだ時点で 422 になり、
        // renderDescription まで到達しない（呼び出し側は null へ畳む）
        // 単発の形では必須（items の形では送らない）
        description: t.Optional(t.String({ maxLength: MAX_DESCRIPTION_LENGTH })),
        // 説明文の印から札の字を引く表（API の `mentions`）。札は表の名前を text として描くだけで、
        // 権限の境は動かない（表は呼び出し側が既に API から受け取った物）。件数と名前の長さは有界にする
        mentions: t.Optional(mentionsSchema(false)),
        // まとめて描く形。各要素も単発と同じ字種で縛る
        items: t.Optional(
          t.Array(
            t.Object({
              // 長さは handler が合計で見る（スキーマの maxLength は UTF-16 単位で数える）
              description: t.String(),
              // 字種と長さは handler で見る（不正な要素だけをプレーン表示にする）
              scope: t.String(),
              profile: t.Optional(t.Literal('comment')),
              tenant: t.Optional(tenantSchema),
              mentions: t.Optional(mentionsSchema(true)),
              currentUserId: t.Optional(t.Union([t.String({ format: 'uuid' }), t.Null()])),
            }),
            { minItems: 1, maxItems: MAX_BATCH_ITEMS },
          ),
        ),
      }),
    },
  );
