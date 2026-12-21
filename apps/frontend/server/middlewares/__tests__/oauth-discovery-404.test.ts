// @vitest-environment node
import { Elysia } from 'elysia';
import { afterEach, describe, expect, it, vi } from 'vitest';

// server/settings/env.ts validates APP_URL when the module loads.
vi.hoisted(() => {
  process.env.APP_URL ??= 'http://localhost:3000';
});

import { apiProxyPlugin } from '../api-proxy';
import {
  NO_SUCH_METADATA,
  REGISTRATION_UNSUPPORTED,
  oauthDiscovery404Plugin,
} from '../oauth-discovery-404';

const PAGE_HTML = '<!DOCTYPE html><html><body>page</body></html>';

/**
 * 本番の server の形: Vike の画面の handler は、最後の `/*` に据わる（@vikejs/elysia）。
 * どの method・どの道でも 200 の HTML を返す物で代用する。ここへ落ちた要求が、
 * 本番で HTML を返していた要求である。
 */
function pageHandler() {
  return new Elysia().all(
    '/*',
    () => new Response(PAGE_HTML, { headers: { 'Content-Type': 'text/html; charset=utf-8' } }),
  );
}

/** 画面の handler を先に据え、そのあとで api-proxy と 404 の plugin を足す（elysia.ts の順）。 */
function serverLike() {
  return new Elysia().use(pageHandler()).use(apiProxyPlugin).use(oauthDiscovery404Plugin);
}

async function expectJsonNotFound(response: Response, description: string) {
  expect(response.status).toBe(404);
  expect(response.headers.get('content-type')).toMatch(/^application\/json/);
  expect(response.headers.get('cache-control')).toBe('no-store');
  expect(response.headers.get('x-content-type-options')).toBe('nosniff');
  expect(await response.json()).toEqual({ error: 'not_found', error_description: description });
}

afterEach(() => {
  vi.unstubAllGlobals();
});

describe('oauthDiscovery404Plugin: POST /register', () => {
  it('answers with a JSON 404, not the sign-up page', async () => {
    const app = serverLike();

    // MCP の SDK が登録で撃つ形（クライアントのメタデータを JSON で POST）
    const response = await app.handle(
      new Request('http://localhost/register', {
        method: 'POST',
        headers: { 'content-type': 'application/json' },
        body: JSON.stringify({
          client_name: 'client',
          redirect_uris: ['http://127.0.0.1:1234/callback'],
          grant_types: ['authorization_code', 'refresh_token'],
          response_types: ['code'],
          token_endpoint_auth_method: 'none',
        }),
      }),
    );

    await expectJsonNotFound(response, REGISTRATION_UNSUPPORTED);
  });

  it.each([
    ['no body', undefined, undefined],
    ['a form body', 'a=b', 'application/x-www-form-urlencoded'],
    ['a body that is not JSON', 'not json', 'application/json'],
  ])('answers the same with %s', async (_label, body, contentType) => {
    const response = await serverLike().handle(
      new Request('http://localhost/register', {
        method: 'POST',
        headers: contentType ? { 'content-type': contentType } : undefined,
        body,
      }),
    );

    await expectJsonNotFound(response, REGISTRATION_UNSUPPORTED);
  });

  it('leaves GET /register to the sign-up page', async () => {
    const response = await serverLike().handle(new Request('http://localhost/register'));

    expect(response.status).toBe(200);
    expect(response.headers.get('content-type')).toMatch(/^text\/html/);
    expect(await response.text()).toBe(PAGE_HTML);
  });

  it('does not claim GET /register by itself (it is not in the route table)', () => {
    const routes = oauthDiscovery404Plugin.routes.map(({ method, path }) => `${method} ${path}`);

    expect(routes).toContain('POST /register');
    expect(routes).not.toContain('GET /register');
    expect(routes).not.toContain('ALL /register');
  });

  it('does not change other pages, nor POST to other paths', async () => {
    const app = serverLike();

    for (const path of [
      '/',
      '/signin',
      '/signup',
      '/register/extra',
      '/registered',
      '/oauth/authorize',
    ]) {
      const response = await app.handle(new Request(`http://localhost${path}`));
      expect(response.headers.get('content-type'), path).toMatch(/^text\/html/);
      expect(await response.text(), path).toBe(PAGE_HTML);
    }
    const other = await app.handle(
      new Request('http://localhost/signup', { method: 'POST', body: '{}' }),
    );
    expect(other.headers.get('content-type')).toMatch(/^text\/html/);
  });
});

describe('oauthDiscovery404Plugin: /.well-known/*', () => {
  // MCP の SDK（TypeScript・Python）が発見で撃ちうる、この server に無い文書の道
  it.each([
    '/.well-known/openid-configuration',
    '/.well-known/openid-configuration/api/mcp',
    '/.well-known/oauth-protected-resource',
    '/.well-known/oauth-protected-resource/api/other',
    '/.well-known/oauth-authorization-server/api/mcp',
    '/.well-known/nothing-here',
  ])('answers GET %s with a JSON 404', async (pathname) => {
    const response = await serverLike().handle(new Request(`http://localhost${pathname}`));

    await expectJsonNotFound(response, NO_SUCH_METADATA);
  });

  it.each(['POST', 'PUT', 'DELETE'])(
    'answers %s /.well-known/openid-configuration with a JSON 404',
    async (method) => {
      const response = await serverLike().handle(
        new Request('http://localhost/.well-known/openid-configuration', {
          method,
          body: '{}',
        }),
      );

      await expectJsonNotFound(response, NO_SUCH_METADATA);
    },
  );

  it('answers HEAD with the 404 JSON headers', async () => {
    const response = await serverLike().handle(
      new Request('http://localhost/.well-known/openid-configuration', { method: 'HEAD' }),
    );

    expect(response.status).toBe(404);
    expect(response.headers.get('content-type')).toMatch(/^application\/json/);
  });

  it('does not eat the two metadata documents api-proxy forwards', async () => {
    const seen: string[] = [];
    vi.stubGlobal('fetch', async (input: string | URL | Request) => {
      seen.push(new URL(input instanceof Request ? input.url : String(input)).pathname);
      return Response.json({ issuer: 'https://task.example.com' });
    });
    const app = serverLike();

    for (const pathname of [
      '/.well-known/oauth-protected-resource/api/mcp',
      '/.well-known/oauth-authorization-server',
    ]) {
      const response = await app.handle(new Request(`http://localhost${pathname}`));
      expect(response.status, pathname).toBe(200);
      expect(await response.json(), pathname).toEqual({ issuer: 'https://task.example.com' });
    }
    expect(seen).toEqual([
      '/.well-known/oauth-protected-resource/api/mcp',
      '/.well-known/oauth-authorization-server',
    ]);
  });

  it('does not cover paths outside /.well-known/', async () => {
    const response = await serverLike().handle(
      new Request('http://localhost/well-known/openid-configuration'),
    );

    expect(response.headers.get('content-type')).toMatch(/^text\/html/);
  });
});

describe('getApp: the 404 plugin is part of the server', () => {
  it('registers its routes on the real app', async () => {
    const { getApp } = await import('../../elysia');
    const routes = getApp().routes.map(({ method, path }) => `${method} ${path}`);

    expect(routes).toContain('POST /register');
    expect(routes).toContain('ALL /.well-known/*');
    // 利用者登録の画面は Vike の担当のまま
    expect(routes).not.toContain('GET /register');
  });
});
