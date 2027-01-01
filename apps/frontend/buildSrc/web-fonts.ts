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
 * - build: dist/client/fonts/web/ の下へ写す（storybook の build も同じ）
 *
 * 字と一緒に、各 package の LICENSE（SIL Open Font License 1.1）を、中身を変えずに /fonts/web/licenses/<字>/LICENSE.txt で配る
 * （拡張子があると、配る server が text/plain で返し、browser が保存を促さない）。
 * 配る @font-face の CSS の頭にも、三つの字の著作権表示とライセンスの置き場を、minify で消えぬ注釈（/*! で始まる物）で書く。
 * OFL 1.1 の第 2 条は、再配布する写しに著作権表示とライセンスを含めるよう求めている。
 *
 * storybook の build は base が './' で、配る場所の下の道（VRT の /api/v1/builds/{id}/storybook/ など）で開かれる。
 * base が相対の時は、CSS から字を CSS の file の位置からの相対の道（../fonts/web/…）で指す。
 * 本番の build（base が '/'）は絶対の道のまま（asset にせず、preload を並べないため）。
 */

/** 字の file を配る道 */
export const WEB_FONTS_PREFIX = '/fonts/web/';

/** @font-face を渡す virtual module の名。+Head.vue と storybook の preview が読む */
export const WEB_FONTS_MODULE = 'virtual:web-fonts.css';

/**
 * 字の注釈だけを渡す virtual module の名。storybook の preview が、tailwind.css より先に読む。
 *
 * CSS の minify（lightningcss）は、file の頭に続けて並ぶ `/*!` の注釈だけを残し、途中の物は消す。
 * storybook の build は tailwind と字の CSS を一つの file にまとめるので、字の注釈が途中に来て消える。
 * 注釈だけを先に読ませると、file の頭に字の注釈と tailwind の注釈が続けて並び、両方が残る。
 * 本番の build は字の CSS が別の file になり、その頭に注釈が来るので、+Head.vue は読まない。
 */
export const WEB_FONTS_NOTICE_MODULE = 'virtual:web-fonts-notice.css';

const require = createRequire(import.meta.url);

/**
 * 同梱する字。family は tailwind.css の --font-sans と同じ名にする（package の CSS の名は「… Variable」）。
 * どれも太さの軸を持つ可変の字で、package の wght.css が太さの軸だけの file を指す。
 * package の名は字のまま書く（knip などの道具が、依存の使い所を読めるように）。
 */
export const WEB_FONTS = [
  {
    family: 'Google Sans Flex',
    slug: 'google-sans-flex',
    css: 'wght.css',
    root: () => path.dirname(require.resolve('@fontsource-variable/google-sans-flex/package.json')),
  },
  {
    family: 'Noto Sans JP',
    slug: 'noto-sans-jp',
    css: 'wght.css',
    root: () => path.dirname(require.resolve('@fontsource-variable/noto-sans-jp/package.json')),
  },
  {
    family: 'Noto Sans',
    slug: 'noto-sans',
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

/** LICENSE の配る名（/fonts/web/ の下） */
function licenseName(slug: string): string {
  return `licenses/${slug}/LICENSE.txt`;
}

/** 各 package の LICENSE の配る名（/fonts/web/ の下）→ 実体の絶対 path。中身は package の物のまま配る */
export function webFontLicenses(): Map<string, string> {
  return new Map(
    WEB_FONTS.map((font) => [licenseName(font.slug), path.join(font.root(), 'LICENSE')]),
  );
}

/**
 * CSS の頭に置く注釈。三つの字の著作権表示（各 package の LICENSE の頭の行のまま）、ライセンス、
 * LICENSE.txt の道を書く。`/*!` で始めるので、CSS の minify でも消えない。
 */
export async function webFontsNotice(urlPrefix: string = WEB_FONTS_PREFIX): Promise<string> {
  const lines = ['/*! Bundled body fonts'];
  for (const font of WEB_FONTS) {
    const license = await fs.readFile(path.join(font.root(), 'LICENSE'), 'utf8');
    const copyright =
      license
        .split('\n')
        .find((line) => line.trim() !== '')
        ?.trim() ?? '';
    if (!copyright.startsWith('Copyright ')) {
      throw new Error(`${font.family} の LICENSE の頭に著作権表示が無い`);
    }
    lines.push(` * ${font.family}: ${copyright}`);
  }
  lines.push(
    ' * Licensed under the SIL Open Font License, Version 1.1 (https://openfontlicense.org).',
  );
  for (const font of WEB_FONTS) {
    lines.push(` * ${font.family} license: ${urlPrefix}${licenseName(font.slug)}`);
  }
  const body = lines.join('\n');
  // 注釈の中に注釈の閉じ（*/）が入ると、CSS が壊れる
  if (body.includes('*/')) throw new Error('字の注釈の中に */ が入った');
  return `${body}\n */\n`;
}

/** /fonts/web/ の下で配る物の全て（字と LICENSE） */
export async function webFontAssets(): Promise<Map<string, string>> {
  return new Map([...(await webFontFiles()), ...webFontLicenses()]);
}

/**
 * CSS から字を指す道の頭。base が相対（storybook の build の './'）なら、CSS の file の置き場
 * （build.assetsDir）からの相対の道、そうでなければ /fonts/web/ の絶対の道。
 */
export function webFontUrlPrefix(base: string, assetsDir: string): string {
  if (base.startsWith('/') || /^[a-z]+:/i.test(base)) return WEB_FONTS_PREFIX;
  return `${path.posix.relative(assetsDir, WEB_FONTS_PREFIX.slice(1)) || '.'}/`;
}

/** virtual module の id から query（?direct・?import・?t=… など）を除いた物 */
function withoutQuery(id: string): string {
  return id.split('?', 1)[0]!;
}

/** virtual:web-fonts.css の中身 */
export async function webFontsCss(urlPrefix: string = WEB_FONTS_PREFIX): Promise<string> {
  const faces = (await webFontFaces())
    .map((face) =>
      [
        '@font-face {',
        `  font-family: '${face.family}';`,
        '  font-style: normal;',
        '  font-display: swap;',
        `  font-weight: ${WEB_FONT_WEIGHT};`,
        `  src: url('${urlPrefix}${face.name}') format('${face.format}');`,
        `  unicode-range: ${face.unicodeRange};`,
        '}',
      ].join('\n'),
    )
    .join('\n\n');
  return `${await webFontsNotice(urlPrefix)}\n${faces}\n`;
}

export function webFonts(): Plugin[] {
  let urlPrefix = WEB_FONTS_PREFIX;
  const css: Plugin = {
    name: 'app:web-fonts-css',
    // vike dev は head に /@id/__x00__virtual:web-fonts.css?direct を並べるので、query を除いて比べる
    resolveId(id) {
      const bare = withoutQuery(id);
      return bare === WEB_FONTS_MODULE || bare === WEB_FONTS_NOTICE_MODULE
        ? `\0${bare}${id.slice(bare.length)}`
        : undefined;
    },
    async load(id) {
      const bare = withoutQuery(id);
      if (bare === `\0${WEB_FONTS_MODULE}`) return await webFontsCss(urlPrefix);
      if (bare === `\0${WEB_FONTS_NOTICE_MODULE}`) return await webFontsNotice(urlPrefix);
      return undefined;
    },
    // CSS の url() が字を /fonts/web/ の道で指すのは、asset にしないための意図である。
    // Vite は解けぬ道を「build の時に解けぬ」と字ごとに warning で出すので、この道の物だけ黙らせる
    configResolved(config) {
      urlPrefix = webFontUrlPrefix(config.base, config.build.assetsDir);
      const quiet = (message: string) =>
        message.trimStart().startsWith(urlPrefix) &&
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
        const file = (await webFontAssets()).get(pathname.slice(WEB_FONTS_PREFIX.length));
        if (!file) {
          res.statusCode = 404;
          res.end();
          return;
        }
        res.setHeader(
          'Content-Type',
          file.endsWith('.woff2') ? 'font/woff2' : 'text/plain; charset=utf-8',
        );
        res.end(await fs.readFile(file));
      });
    },
    applyToEnvironment: (environment) => environment.name === 'client',
    async generateBundle() {
      for (const [name, file] of await webFontAssets()) {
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
