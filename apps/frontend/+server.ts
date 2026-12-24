import type { Server } from 'vike/types';
import { getApp } from './server/elysia';
import { officeViewerStaticHeaders } from './server/office-viewer-headers';
import { pdfViewerStaticHeaders } from './server/pdf-viewer-headers';
import { pwaStaticHeaders } from './server/pwa';

const port = process.env.PORT ? parseInt(process.env.PORT, 10) : 3000;

let app: ReturnType<typeof getApp> | undefined;

// Lazy-init: Vike HMR can reload +server.ts before elysia exports are ready (app undefined → 500).
function serverApp() {
  app ??= getApp();
  return app;
}

// https://vike.dev/server
export default {
  fetch(request, ...args) {
    return serverApp().fetch(request, ...args);
  },
  prod: {
    port,
    // 静的な物（dist/client）は Elysia より前で配られる。/sw.js と、添付の PDF の viewer
    // （/pdf-viewer/）の header はここで揃える。
    // office の host（Office の文書のプレビュー）は、/office-viewer/ の外を返さぬ。最初に振り分ける
    middleware: [officeViewerStaticHeaders, pwaStaticHeaders, pdfViewerStaticHeaders],
  },
} satisfies Server;
