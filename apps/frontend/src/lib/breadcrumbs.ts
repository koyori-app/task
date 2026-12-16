export type BreadcrumbSegment = {
  name: string;
  href: string;
  current: boolean;
};

export type BreadcrumbState = {
  segments: BreadcrumbSegment[];
  loading: boolean;
};

export function breadcrumbSegments(
  entries: readonly { name: string; href: string }[],
): BreadcrumbSegment[] {
  return entries.map((entry, index) => ({ ...entry, current: index === entries.length - 1 }));
}

/** 将来の公開ページ用。画面には差し込まず、呼び出し側が公開可否と origin を決める。 */
export function toBreadcrumbList(segments: readonly BreadcrumbSegment[], origin: string) {
  const base = new URL(origin);
  if (!['https:', 'http:'].includes(base.protocol)) {
    throw new TypeError('Breadcrumb origin must use HTTP or HTTPS');
  }
  return {
    '@context': 'https://schema.org',
    '@type': 'BreadcrumbList',
    itemListElement: segments.map((segment, index) => ({
      '@type': 'ListItem',
      position: index + 1,
      name: segment.name,
      ...(index === segments.length - 1 ? {} : { item: new URL(segment.href, base.origin).href }),
    })),
  };
}

/**
 * 段の組み立て方の種別。ここに無い綴りを台帳へ書くとコンパイルが通らない。
 *
 * 型を閉じておかないと `kind` が string に広がり、綴り違いが
 * `useBreadcrumbs` のどの分岐にも当たらないまま task 扱いへ落ちて、
 * 骨組みを出したまま固まる（「登録し忘れたら何も出さない」の決めが破れる）。
 */
type RouteKind = 'static' | 'home' | 'tenant' | 'project' | 'task' | 'document';

/** 共通レイアウトのルート台帳。未知のページに他ページの段を流用しない。 */
export function breadcrumbRoute(pathname: string, params: Record<string, string | undefined>) {
  const tenant = encodeURIComponent(params.tenant ?? '');
  const project = encodeURIComponent(params.projectKey ?? '');
  const task = encodeURIComponent(params.taskId ?? '');
  const user = encodeURIComponent(params.userId ?? '');
  const file = encodeURIComponent(params.fileId ?? '');
  const pr = encodeURIComponent(params.prNumber ?? '');
  const tenantBase = `/${tenant}`;
  const projectBase = `${tenantBase}/projects/${project}`;
  const routes = new Map<string, { kind: RouteKind; name: string }>([
    ['/', { kind: 'static', name: 'ホーム' }],
    ['/settings/profile', { kind: 'static', name: 'プロフィール' }],
    ['/settings/security', { kind: 'static', name: 'セキュリティ' }],
    ['/settings/tokens', { kind: 'static', name: 'API トークン' }],
    ['/settings/apps', { kind: 'static', name: '連携中のアプリ' }],
    ['/notifications', { kind: 'static', name: '通知' }],
    ['/admin/users', { kind: 'static', name: '管理: ユーザー' }],
    ['/admin/settings', { kind: 'static', name: '管理: システム設定' }],
    ...(user
      ? ([[`/admin/users/${user}`, { kind: 'static', name: 'ユーザー詳細' }]] as const)
      : []),
    ...(tenant
      ? ([
          [tenantBase, { kind: 'home', name: 'ホーム' }],
          [`${tenantBase}/my-tasks`, { kind: 'home', name: 'My Tasks' }],
          [`${tenantBase}/calendar`, { kind: 'home', name: 'カレンダー' }],
          [`${tenantBase}/settings`, { kind: 'tenant', name: 'テナント設定' }],
          [`${tenantBase}/settings/members`, { kind: 'tenant', name: 'メンバー' }],
          [`${tenantBase}/settings/security`, { kind: 'tenant', name: 'セキュリティ' }],
          [`${tenantBase}/settings/audit-logs`, { kind: 'tenant', name: '監査ログ' }],
          [`${tenantBase}/projects/new`, { kind: 'tenant', name: 'プロジェクト作成' }],
          ...(user
            ? ([[`${tenantBase}/users/${user}`, { kind: 'home', name: 'プロフィール' }]] as const)
            : []),
        ] as const)
      : []),
    ...(tenant && project
      ? ([
          [`${projectBase}/tasks`, { kind: 'project', name: '' }],
          [`${projectBase}/settings`, { kind: 'project', name: 'プロジェクト設定' }],
          [`${projectBase}/reviews`, { kind: 'project', name: 'レビュー' }],
          // PR の詳細も、一覧と同じ「レビュー」の段で出す
          ...(pr
            ? ([[`${projectBase}/reviews/${pr}`, { kind: 'project', name: 'レビュー' }]] as const)
            : []),
          [`${projectBase}/docs`, { kind: 'project', name: 'ドキュメント' }],
          ...(file
            ? ([[`${projectBase}/docs/${file}`, { kind: 'document', name: '' }]] as const)
            : []),
          ...(task
            ? ([[`${projectBase}/tasks/${task}`, { kind: 'task', name: '' }]] as const)
            : []),
        ] as const)
      : []),
  ]);
  return routes.get(pathname.replace(/\/$/, '') || '/');
}
