import { Elysia } from 'elysia';

/**
 * MCP の OAuth クライアントが「無ければ 404」と決めて撃つ道に、HTML でなく JSON の 404 を返す。
 *
 * この SSR server は、Elysia の routes に当たらなかった全ての道を Vike の画面へ渡す
 * （`@vikejs/elysia` は画面の handler を最後の `/*` に据える）。そのため、backend も SSR も
 * 持たぬ道へ来た要求に、画面の HTML が返っていた:
 *
 * - `POST /register`: 利用者登録の画面（`/register`）と同じ道。Vike は method を見ず、
 *   200 の HTML を返す。MCP の SDK（Python）は、認可サーバーの文書に `registration_endpoint` が
 *   無くても慣例の `/register` へ登録を POST し、HTML を JSON として読めずに
 *   「Invalid registration response … <!DOCTYPE html>」で落ちる。
 * - `/.well-known/openid-configuration` など、`/.well-known/` の下の他の道: 404 だが本文は
 *   Vike の誤りの画面の HTML。SDK が発見の途中で撃ち、404 は読み飛ばして次へ進むが、
 *   本文を JSON として読む実装があると誤る。
 *
 * ここで返す 404 は、**この server がその文書・口を持たぬ**という事実だけを言う。
 * 本文は OAuth の誤りの形（`error` と `error_description`）に揃えた。RFC 7591 §3.2.2 の誤りの
 * 符号（`invalid_redirect_uri` など）は 400 のもので、「口が無い」を表す符号は無いので、
 * 404 の `not_found` とした。
 *
 * 触らぬもの:
 * - `GET /register`（利用者登録の画面）。ここは POST だけを受ける。
 * - `/.well-known/oauth-protected-resource/api/mcp` と `/.well-known/oauth-authorization-server`
 *   の GET は api-proxy が backend へ運ぶ。静的な道は `/*` より先に当たるので、ここの
 *   `/.well-known/*` に食われぬ。
 * - `/.well-known/` の外の道。frontend の他の頁の振る舞いは変えぬ。
 */
const NO_STORE_JSON = {
  'Content-Type': 'application/json; charset=utf-8',
  'Cache-Control': 'no-store',
  'X-Content-Type-Options': 'nosniff',
} as const;

export const REGISTRATION_UNSUPPORTED =
  'Dynamic client registration (RFC 7591) is not supported. This server advertises ' +
  'client_id_metadata_document_supported; use a Client ID Metadata Document as the client_id.';

export const NO_SUCH_METADATA = 'No such metadata document on this server.';

function jsonNotFound(description: string): Response {
  return new Response(JSON.stringify({ error: 'not_found', error_description: description }), {
    status: 404,
    headers: NO_STORE_JSON,
  });
}

export const oauthDiscovery404Plugin = new Elysia({ name: 'oauth-discovery-404' })
  // GET /register は利用者登録の画面。POST だけを JSON の 404 にする。
  .post('/register', () => jsonNotFound(REGISTRATION_UNSUPPORTED), { parse: 'none' })
  .all('/.well-known/*', () => jsonNotFound(NO_SUCH_METADATA), { parse: 'none' });
