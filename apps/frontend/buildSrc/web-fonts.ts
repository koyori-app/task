import { createHash } from 'node:crypto';
import { promises as fs } from 'node:fs';
import { createRequire } from 'node:module';
import path from 'node:path';

import type { Plugin } from 'vite';

/**
 * 本文の字（Google Sans Flex・Noto Sans JP・Noto Sans）を、Google Fonts から読まずに自分で配る（TASK-950）。
 *
 * 字の file は @fontsource-variable の package の中の物を、/fonts/web/ の下へ中身の hash を名に入れて写して配る。
 * 中身が変われば URL も変わるので、版を上げても browser や CDN の cache に古い字が残らない。
 *
 * CSS の url() から package の字を指すと Vite の asset になり、vike がどの頁の head にも
 * <link rel="preload"> を並べる（Noto Sans JP は unicode-range の小分けが百を越える）。
 * 絶対の道で指せば asset にならず preload されないので、unicode-range で要る小分けだけが読まれる。
 *
 * @font-face は、package の CSS からその都度組み、virtual module（virtual:web-fonts.css）として渡す。
 * git に生成物を置かないので、package の版を上げても組み直しの手は要らない。
 *
 * - dev（storybook を含む）: /fonts/web/ の下を package から直に返す
 * - build: dist/client/fonts/web/ の下へ写す
 */

/** 字の file を配る道 */
export const WEB_FONTS_PREFIX = '/fonts/web/';

/** @font-face を渡す virtual module の名。+Head.vue と storybook の preview が読む */
export const WEB_FONTS_MODULE = 'virtual:web-fonts.css';
const RESOLVED_WEB_FONTS_MODULE = `\0${WEB_FONTS_MODULE}`;

const require = createRequire(import.meta.url);

/**
 * 同梱する字。family は tailwind.css の --font-sans と同じ名にする（package の CSS の名は「… Variable」）。
 * どれも太さの軸を持つ可変の字で、package の wght.css が太さの軸だけの file を指す。
 * package の名は字のまま書く（knip などの道具が、依存の使い所を読めるように）。
 */
export const WEB_FONTS = [
  {
    family: 'Google Sans Flex',
    css: 'wght.css',
    root: () => path.dirname(require.resolve('@fontsource-variable/google-sans-flex/package.json')),
  },
  {
    family: 'Noto Sans JP',
    css: 'wght.css',
    root: () => path.dirname(require.resolve('@fontsource-variable/noto-sans-jp/package.json')),
  },
  {
    family: 'Noto Sans',
    css: 'wght.css',
    root: () => path.dirname(require.resolve('@fontsource-variable/noto-sans/package.json')),
  },
] as const;

/** 使う太さの範囲。前の Google Fonts の指定（wght@400..700）と同じにする */
export const WEB_FONT_WEIGHT = '400 700';

export type WebFontFace = {
  family: string;
  /** 配る名（package の file の名に、中身の hash を入れた物） */
  name: string;
  /** package の中の実体の絶対 path */
  file: string;
  format: string;
  unicodeRange: string;
};

/** 中身の hash を入れた名。`noto-sans-jp-japanese-wght-normal-1.woff2` → `noto-sans-jp-japanese-wght-normal-1.<hash>.woff2` */
export function hashedName(name: string, content: Uint8Array): string {
  const hash = createHash('sha256').update(content).digest('base64url').slice(0, 10);
  const ext = path.extname(name);
  return `${name.slice(0, name.length - ext.length)}.${hash}${ext}`;
}

function property(block: string, name: string): string | undefined {
  return new RegExp(`(?:^|;|\\{)\\s*${name}\\s*:\\s*([^;]+);`).exec(block)?.[1]?.trim();
}

let facesOnce: Promise<WebFontFace[]> | undefined;

/**
 * package の CSS の @font-face を読み、字ごとに並べる（package の CSS の順のまま）。
 * 字の file を全て読んで hash を取るので、一つの process の中では一度だけ組む。
 */
export function webFontFaces(): Promise<WebFontFace[]> {
  facesOnce ??= readWebFontFaces();
  return facesOnce;
}

async function readWebFontFaces(): Promise<WebFontFace[]> {
  const faces: WebFontFace[] = [];
  for (const font of WEB_FONTS) {
    const root = font.root();
    const css = await fs.readFile(path.join(root, font.css), 'utf8');
    for (const [, block] of css.matchAll(/@font-face\s*\{([^}]*)\}/g)) {
      if (property(block!, 'font-style') !== 'normal') continue;
      const src =
        /url\(\s*['"]?\.\/files\/([^'")\s]+)['"]?\s*\)\s*format\(\s*['"]([^'"]+)['"]\s*\)/.exec(
          property(block!, 'src') ?? '',
        );
      const unicodeRange = property(block!, 'unicode-range');
      if (!src || !unicodeRange) {
        throw new Error(
          `${font.family} の ${font.css}: @font-face の src か unicode-range が読めない`,
        );
      }
      const [, base, format] = src;
      const file = path.join(root, 'files', base!);
      faces.push({
        family: font.family,
        name: hashedName(base!, await fs.readFile(file)),
        file,
        format: format!,
        unicodeRange,
      });
    }
  }
  const names = new Set<string>();
  for (const face of faces) {
    if (names.has(face.name)) throw new Error(`字の file の名が重なった: ${face.name}`);
    names.add(face.name);
  }
  return faces;
}

/** 配る名 → 実体の絶対 path */
export async function webFontFiles(): Promise<Map<string, string>> {
  return new Map((await webFontFaces()).map((face) => [face.name, face.file]));
}

/** virtual:web-fonts.css の中身 */
export async function webFontsCss(): Promise<string> {
  return (await webFontFaces())
    .map((face) =>
      [
        '@font-face {',
        `  font-family: '${face.family}';`,
        '  font-style: normal;',
        '  font-display: swap;',
        `  font-weight: ${WEB_FONT_WEIGHT};`,
        `  src: url('${WEB_FONTS_PREFIX}${face.name}') format('${face.format}');`,
        `  unicode-range: ${face.unicodeRange};`,
        '}',
      ].join('\n'),
    )
    .join('\n\n')
    .concat('\n');
}

export function webFonts(): Plugin[] {
  const css: Plugin = {
    name: 'app:web-fonts-css',
    resolveId(id) {
      return id === WEB_FONTS_MODULE ? RESOLVED_WEB_FONTS_MODULE : undefined;
    },
    async load(id) {
      return id === RESOLVED_WEB_FONTS_MODULE ? await webFontsCss() : undefined;
    },
    // CSS の url() が /fonts/web/ を絶対の道で指すのは、asset にしないための意図である。
    // Vite は public/ に無い絶対の道を「build の時に解けぬ」と字ごとに warning で出すので、この道の物だけ黙らせる
    configResolved(config) {
      const quiet = (message: string) =>
        message.trimStart().startsWith(WEB_FONTS_PREFIX) &&
        message.includes("didn't resolve at build time");
      const { warn, warnOnce } = config.logger;
      config.logger.warn = (message, options) => {
        if (!quiet(message)) warn(message, options);
      };
      config.logger.warnOnce = (message, options) => {
        if (!quiet(message)) warnOnce(message, options);
      };
    },
  };
  const serve: Plugin = {
    name: 'app:web-fonts',
    configureServer(server) {
      server.middlewares.use(async (req, res, next) => {
        const pathname = new URL(req.url ?? '/', 'http://localhost').pathname;
        if (!pathname.startsWith(WEB_FONTS_PREFIX)) return next();
        const file = (await webFontFiles()).get(pathname.slice(WEB_FONTS_PREFIX.length));
        if (!file) {
          res.statusCode = 404;
          res.end();
          return;
        }
        res.setHeader('Content-Type', 'font/woff2');
        res.end(await fs.readFile(file));
      });
    },
    applyToEnvironment: (environment) => environment.name === 'client',
    async generateBundle() {
      for (const [name, file] of await webFontFiles()) {
        this.emitFile({
          type: 'asset',
          fileName: `${WEB_FONTS_PREFIX.slice(1)}${name}`,
          source: await fs.readFile(file),
        });
      }
    },
  };
  return [css, serve];
}
