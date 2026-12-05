import { vi } from 'vitest';

import { renderBatch, type RenderInput } from '../../../server/middlewares/render-batch';

/**
 * 描画の口（POST /internal/render-description）を、サーバと同じ描画（`renderBatch`）で答える
 * fetch に差し替える。コメント・指摘の部品の試験が、描画の結果（sanitize・札・脚注）をそのまま見られる。
 * 入口（認証・長さ・スキーマ）は server/middlewares の試験が見る。happy-dom の Request は
 * content-length を落とすので、ここではプラグインを通さない。
 */
export function stubRenderServer(other: (request: Request) => Promise<Response> = unexpected) {
  const renders: { items: RenderInput[] }[] = [];
  const fetchMock = vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
    const url = String(input instanceof Request ? input.url : input);
    if (url.endsWith('/internal/render-description')) {
      const body = JSON.parse(init?.body as string) as { items: RenderInput[] };
      renders.push(body);
      return Response.json({ items: await renderBatch(body.items) });
    }
    return other(input instanceof Request ? input : new Request(url, init));
  });
  vi.stubGlobal('fetch', fetchMock);
  return { renders, fetchMock };
}

async function unexpected(request: Request): Promise<Response> {
  throw new Error(`unexpected fetch: ${request.url}`);
}
