import { getCurrentScope } from '@sentry/vue';
import type * as SentryVue from '@sentry/vue';

/**
 * 頁の route（vike の filesystem routing。`src/pages/**` の `+Page.vue` の dir）。
 * `@name` が param。`sentry-route-names.test.ts` が dir の実物と突き合わせるので、頁を足した・動かした時は
 * ここも直す（直さぬと試験が落ちる）。
 */
export const PAGE_ROUTES: readonly string[] = [
  '/',
  '/notifications',
  '/invitations/accept',
  '/auth/reset-password',
  '/auth/2fa',
  '/signup',
  '/signin',
  '/oauth/authorize',
  '/verify-email',
  '/desktop/authorize',
  '/admin/settings',
  '/admin/users',
  '/admin/users/@userId',
  '/settings/apps',
  '/settings/theme',
  '/settings/security',
  '/settings/preferences',
  '/settings/tokens',
  '/settings/profile',
  '/settings/experiments',
  '/@tenant',
  '/@tenant/calendar',
  '/@tenant/gantt',
  '/@tenant/my-tasks',
  '/@tenant/settings',
  '/@tenant/settings/members',
  '/@tenant/settings/audit-logs',
  '/@tenant/settings/security',
  '/@tenant/users/@userId',
  '/@tenant/projects/new',
  '/@tenant/projects/@projectKey/docs',
  '/@tenant/projects/@projectKey/docs/@fileId',
  '/@tenant/projects/@projectKey/gantt',
  '/@tenant/projects/@projectKey/reviews',
  '/@tenant/projects/@projectKey/reviews/@prNumber',
  '/@tenant/projects/@projectKey/settings',
  '/@tenant/projects/@projectKey/tasks',
  '/@tenant/projects/@projectKey/tasks/@taskId',
];

/**
 * route を引けぬ path（404 や未知の path）の名。path を残すと、テナントの名や課題のキー、
 * URL に載ったトークンが名に入りうるので、固定の名にする。
 */
export const UNKNOWN_ROUTE_NAME = '<unknown route>';

// `@sentry/vue` は型を直に出さぬので、公開の関数の引数から引く
type Integration = Parameters<typeof SentryVue.addIntegration>[0];
type StartSpanOptions = Parameters<typeof SentryVue.startSpan>[0];

const splitPath = (path: string): string[] => path.split('/').filter(Boolean);

type CompiledRoute = { segments: string[]; name: string };

// vike と同じ優先: 同じ長さなら、左の segment から順に、静的な segment が param より先に当たる
const compareSpecificity = (a: string[], b: string[]): number => {
  for (let i = 0; i < Math.min(a.length, b.length); i++) {
    const aParam = a[i]!.startsWith('@');
    const bParam = b[i]!.startsWith('@');
    if (aParam !== bParam) return aParam ? 1 : -1;
  }
  return 0;
};

const COMPILED_ROUTES: CompiledRoute[] = PAGE_ROUTES.map((route) => ({
  segments: splitPath(route),
  // Sentry の慣習（`/users/:id`）に合わせ、`@name` を `:name` にして名にする
  name: route.replace(/\/@/g, '/:'),
})).sort((a, b) => compareSpecificity(a.segments, b.segments));

/** path（query・fragment を含まぬ pathname）に当たる route の名。引けねば固定の名。 */
export const routeNameForPath = (pathname: string): string => {
  const actual = splitPath(pathname);
  const route = COMPILED_ROUTES.find(
    ({ segments }) =>
      segments.length === actual.length &&
      segments.every((segment, i) => segment.startsWith('@') || segment === actual[i]),
  );
  return route?.name ?? UNKNOWN_ROUTE_NAME;
};

const pathnameOf = (url: string | undefined): string | undefined => {
  if (!url) return undefined;
  try {
    return new URL(url, window.location.origin).pathname;
  } catch {
    return undefined;
  }
};

const renameToRoute = (options: StartSpanOptions, pathname: string | undefined): string => {
  const name = routeNameForPath(pathname ?? window.location.pathname);
  options.name = name;
  options.attributes = {
    ...options.attributes,
    // 未知の route は「route の形」ではない固定の名なので custom にする
    // SDK の `SENTRY_SEGMENT_NAME_SOURCE`（@sentry/conventions）の値。transaction_info.source になる
    'sentry.segment.name.source': name === UNKNOWN_ROUTE_NAME ? 'custom' : 'route',
  };
  return name;
};

/**
 * vike は Vue Router を使わぬので、SDK は route の形への直しをしない（名は URL の path のまま）。
 * 頁の読み込みと頁の移りの計測の名を route の形にし、source を `route` にする。
 *
 * `beforeStartSpan` は使わぬ: 名を変えると SDK が source を `custom` に上書きし、しかも scope の
 * transaction 名（エラーのイベントの `transaction`）は path のまま残る。この hook は SDK が
 * 統合の `startPageLoadSpan` / `startNavigationSpan` の処理に渡す options を同じ場所で書き換えるので、
 * 名・source・scope の名が揃う。browserTracingIntegration より**前**に並べること（hook は
 * 登録順に走り、SDK の処理は渡された options を読んで span を作る）。
 */
export const routeTransactionNamesIntegration = (): Integration => ({
  name: 'RouteTransactionNames',
  setup(client) {
    client.on('startPageLoadSpan', (options) => {
      // pageload は SDK が scope の名を（path のまま）先に入れてから hook を呼ぶので、ここで直す。
      // 頁の移りは hook の後に options.name から入れるので、直さずともよい。
      getCurrentScope().setTransactionName(renameToRoute(options, window.location.pathname));
    });
    client.on('startNavigationSpan', (options, navigation) => {
      renameToRoute(options, pathnameOf(navigation?.url));
    });
  },
});
