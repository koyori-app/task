import { enhance, MiddlewareOrder, type UniversalMiddleware } from '@universal-middleware/core';

const TASK_PATH =
  /^\/[^/]+\/projects\/[^/]+\/tasks\/[^/]+(?:\/|\/index\.pageContext\.json|\/index\.server\.pageContext\.json)?$/;

/**
 * タスク詳細ページの HTML と遷移用データの応答に `Cache-Control: no-store` を付ける。
 * 公開範囲や表示制限は解除・変更で即座に変わるので、304 やブラウザのキャッシュで旧い内容を
 * 復元させない。エラー時も同じにする。
 */
export const taskNoStore: UniversalMiddleware = enhance(
  (request) => {
    const pathname = new URL(request.url).pathname;
    if (!TASK_PATH.test(pathname)) return;
    return (response: Response) => {
      response.headers.set('Cache-Control', 'no-store');
      return response;
    };
  },
  {
    name: 'app:task-no-store',
    order: MiddlewareOrder.HEADER_MANAGEMENT,
    immutable: false,
  },
);
