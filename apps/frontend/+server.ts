import type { Server } from 'vike/types';
import { getApp } from './server/elysia';
import { immutableStaticHeaders } from './server/immutable-static';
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
    // （/pdf-viewer/）の header、名前に hash を持つ file の長い cache はここで揃える。
    middleware: [pwaStaticHeaders, pdfViewerStaticHeaders, immutableStaticHeaders],
  },
} satisfies Server;
