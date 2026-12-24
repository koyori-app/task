import { createReadStream, promises as fs } from 'node:fs';
import { createRequire } from 'node:module';
import path from 'node:path';

import type { Plugin } from 'vite';

// 配りの header は server/pdf-viewer-headers.ts の関数（本番の server と同じ物）。
// project が別（tsconfig.node.json と tsconfig.json）なので、静的には import せず、dev server が実行時に読む
type HeadersModule = {
  pdfViewerHeaders: (pathname: string, host: string | null) => Record<string, string> | null;
};

const ASSET_PREFIX = '/pdf-viewer/pdfjs/';

/** pdfjs-dist の中の、viewer が使う file（置き場 → 配る先の下の名）。外の CDN には取りに行かぬ */
const SOURCES = [
  { dir: 'build', files: ['pdf.min.mjs', 'pdf.worker.min.mjs'], out: '' },
  { dir: 'cmaps', out: 'cmaps/' },
  { dir: 'standard_fonts', out: 'standard_fonts/' },
  { dir: 'wasm', out: 'wasm/' },
  { dir: 'iccs', out: 'iccs/' },
] as const;

/** 配る先の名（`cmaps/90ms-RKSJ-H.bcmap` など）→ 実体の絶対 path */
async function listAssets(): Promise<Map<string, string>> {
  const require = createRequire(import.meta.url);
  const root = path.dirname(require.resolve('pdfjs-dist/package.json'));
  const assets = new Map<string, string>();
  for (const source of SOURCES) {
    const dir = path.join(root, source.dir);
    const names = 'files' in source ? source.files : await fs.readdir(dir);
    for (const name of names) {
      assets.set(`${source.out}${name}`, path.join(dir, name));
    }
  }
  return assets;
}

const MIME: Record<string, string> = {
  '.mjs': 'text/javascript; charset=utf-8',
  '.wasm': 'application/wasm',
};

/**
 * 添付の PDF の viewer（public/pdf-viewer/）が使う pdf.js の file を配る。
 *
 * - dev: /pdf-viewer/pdfjs/ の下を pdfjs-dist から直に返す
 * - build: dist/client/pdf-viewer/pdfjs/ の下へ写す（外の CDN には取りに行かぬ）
 *
 * 開発の server では、viewer の下の file に配りの header（CORS と CSP）も付ける。
 * 本番は server/pdf-viewer-headers.ts の middleware が付ける。
 */
export function pdfViewerAssets(): Plugin {
  return {
    name: 'app:pdf-viewer-assets',
    configureServer(server) {
      server.middlewares.use(async (req, res, next) => {
        const pathname = new URL(req.url ?? '/', 'http://localhost').pathname;
        if (!pathname.startsWith('/pdf-viewer/')) return next();
        const { pdfViewerHeaders } = (await server.ssrLoadModule(
          '/server/pdf-viewer-headers.ts',
        )) as HeadersModule;
        const headers = pdfViewerHeaders(pathname, req.headers.host ?? null);
        if (!headers) return next();
        for (const [name, value] of Object.entries(headers)) res.setHeader(name, value);
        if (!pathname.startsWith(ASSET_PREFIX)) return next();
        const file = (await listAssets()).get(pathname.slice(ASSET_PREFIX.length));
        if (!file) {
          res.statusCode = 404;
          res.end();
          return;
        }
        const type = MIME[path.extname(file)];
        if (type) res.setHeader('Content-Type', type);
        createReadStream(file).pipe(res);
      });
    },
    applyToEnvironment: (environment) => environment.name === 'client',
    async generateBundle() {
      for (const [name, file] of await listAssets()) {
        this.emitFile({
          type: 'asset',
          fileName: `pdf-viewer/pdfjs/${name}`,
          source: await fs.readFile(file),
        });
      }
    },
  };
}
