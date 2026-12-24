import { execFileSync } from 'node:child_process';
import { createReadStream, existsSync, promises as fs } from 'node:fs';
import { createRequire } from 'node:module';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

import type { Plugin } from 'vite';

// 配りの振り分けと header は server/office-viewer-headers.ts の関数（本番の server と同じ物）。
// project が別（tsconfig.node.json と tsconfig.json）なので、静的には import せず、dev server が実行時に読む
type HeadersModule = {
  officeViewerDecision: (
    host: string | null,
    pathname: string,
  ) => { kind: 'pass' } | { kind: 'reject' } | { kind: 'serve'; headers: Record<string, string> };
};

const PREFIX = '/office-viewer/';
const RESOURCES = `${PREFIX}resources/`;

const frontendRoot = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');

/**
 * 自前で配る字体と効果音の置き場（git の外。README の手順で上流の script が書く）。
 * 無ければ空の一覧を配り、ibisOffice が外（GitHub）へ取りに行かぬようにする。
 */
export const OFFICE_VIEWER_RESOURCES_DIR = path.join(frontendRoot, '.office-viewer-resources');

const EMPTY_LISTS: Record<string, string> = {
  'resource-list.txt': '',
  'font-list.txt': '',
};

function packageRoot(): string {
  const require = createRequire(import.meta.url);
  return path.dirname(require.resolve('@ibisjp/ibis-office/package.json'));
}

async function packageVersion(): Promise<string> {
  const pkg = JSON.parse(await fs.readFile(path.join(packageRoot(), 'package.json'), 'utf8')) as {
    version: string;
  };
  return pkg.version;
}

/** `/office-viewer/<版>/<道>` と `/office-viewer/resources/<道>` を、実体の file へ写す */
async function resolveFile(pathname: string): Promise<string | null> {
  const version = await packageVersion();
  const editorPrefix = `${PREFIX}${version}/`;
  let base: string;
  let rest: string;
  if (pathname.startsWith(editorPrefix)) {
    base = path.join(packageRoot(), 'editor');
    rest = pathname.slice(editorPrefix.length);
  } else if (pathname.startsWith(RESOURCES)) {
    base = OFFICE_VIEWER_RESOURCES_DIR;
    rest = pathname.slice(RESOURCES.length);
  } else {
    return null;
  }
  const file = path.resolve(base, decodeURIComponent(rest));
  if (!file.startsWith(base + path.sep)) return null;
  return file;
}

/**
 * Office の文書のプレビュー（ibisOffice）の file を、別の host から配る。
 *
 * - dev: office の host（`office-viewer.localhost:<port>` など）の `/office-viewer/` を、
 *   `@ibisjp/ibis-office` の editor と自前の字体の置き場から返す。task の host の `/office-viewer/` と、
 *   office の host の他の道は 404。
 * - build: `ibis-office-copy` で `dist/client/office-viewer/<版>/` へ写し、字体の置き場
 *   （無ければ空の一覧）を `dist/client/office-viewer/resources/` へ写す。外の CDN には取りに行かぬ。
 *
 * 本番の振り分けと header は server/office-viewer-headers.ts の middleware が付ける。
 */
export function officeViewerAssets(): Plugin {
  return {
    name: 'app:office-viewer-assets',
    configureServer(server) {
      server.middlewares.use(async (req, res, next) => {
        const pathname = new URL(req.url ?? '/', 'http://localhost').pathname;
        const { officeViewerDecision } = (await server.ssrLoadModule(
          '/server/office-viewer-headers.ts',
        )) as HeadersModule;
        const decision = officeViewerDecision(req.headers.host ?? null, pathname);
        if (decision.kind === 'pass') return next();
        if (decision.kind === 'reject') {
          res.statusCode = 404;
          res.setHeader('Content-Type', 'text/plain; charset=utf-8');
          res.end('Not Found');
          return;
        }
        let file = await resolveFile(pathname);
        const name = path.basename(pathname);
        if (file && !existsSync(file) && pathname.startsWith(RESOURCES) && name in EMPTY_LISTS) {
          for (const [header, value] of Object.entries(decision.headers))
            res.setHeader(header, value);
          res.end(EMPTY_LISTS[name]);
          return;
        }
        if (!file || !existsSync(file) || (await fs.stat(file)).isDirectory()) {
          res.statusCode = 404;
          res.end('Not Found');
          return;
        }
        for (const [header, value] of Object.entries(decision.headers))
          res.setHeader(header, value);
        createReadStream(file).pipe(res);
      });
    },
    applyToEnvironment: (environment) => environment.name === 'client',
    async writeBundle(options) {
      const outDir = options.dir;
      if (!outDir) return;
      const target = path.join(outDir, 'office-viewer');
      // 上流の写しの道具（Node の標準の library だけで動く）で、版ごとの dir へ写す
      execFileSync(
        process.execPath,
        [path.join(packageRoot(), 'bin', 'ibis-office-copy.mjs'), target],
        {
          stdio: 'inherit',
        },
      );
      const resources = path.join(target, 'resources');
      await fs.mkdir(resources, { recursive: true });
      if (existsSync(OFFICE_VIEWER_RESOURCES_DIR)) {
        await fs.cp(OFFICE_VIEWER_RESOURCES_DIR, resources, { recursive: true });
      }
      for (const [name, body] of Object.entries(EMPTY_LISTS)) {
        const file = path.join(resources, name);
        if (!existsSync(file)) await fs.writeFile(file, body);
      }
    },
  };
}
