import { apiProxyPlugin } from '#/middlewares/api-proxy';
import { frameGuard } from '#/middlewares/frame-guard';
import { oauthDiscovery404Plugin } from '#/middlewares/oauth-discovery-404';
import { pwaManifestPlugin } from '#/pwa';
import { prehydrationQueryGuard } from '#/middlewares/prehydration-query-guard';
import { renderDescriptionPlugin } from '#/middlewares/render-description';
import { settingInjector } from '#/middlewares/setting-injector';
import { taskNoStore } from '#/middlewares/task-no-store';
import { staticPlugin } from '@elysiajs/static';
import vike from '@vikejs/elysia';
import { ZxcvbnFactory } from '@zxcvbn-ts/core';
import * as commonPackage from '@zxcvbn-ts/language-common';
import * as jaPackage from '@zxcvbn-ts/language-ja';
import { Elysia, t } from 'elysia';

type PasswordStrength = '' | 'low' | 'medium' | 'high';

const zxcvbn = new ZxcvbnFactory({
  dictionary: {
    ...commonPackage.dictionary,
    ...jaPackage.dictionary,
  },
  graphs: commonPackage.adjacencyGraphs,
});

function scoreToStrength(score: number): PasswordStrength {
  if (score <= 1) return 'low';
  if (score <= 3) return 'medium';
  return 'high';
}

export function getApp() {
  const app = new Elysia();

  vike(app, [prehydrationQueryGuard, frameGuard, settingInjector, taskNoStore]);

  app.use(staticPlugin({ assets: 'server/public', prefix: '/static-assets' }));

  // PWA（TASK-297）: Web App Manifest。
  app.use(pwaManifestPlugin);

  app.post(
    '/internal/password-strength',
    ({ body }) => {
      const { password } = body;
      if (!password) return { strength: '' as const };

      return { strength: scoreToStrength(zxcvbn.check(password).score) };
    },
    {
      body: t.Object({
        password: t.String({ maxLength: 256 }),
      }),
    },
  );

  app.use(renderDescriptionPlugin);

  app.use(apiProxyPlugin);

  // MCP の OAuth クライアントが「無ければ 404」と見て撃つ道（POST /register と /.well-known/ の下の
  // 無い文書）に、Vike の画面の HTML でなく JSON の 404 を返す。api-proxy が運ぶ 2 つの文書は先に当たる。
  app.use(oauthDiscovery404Plugin);

  return app;
}
