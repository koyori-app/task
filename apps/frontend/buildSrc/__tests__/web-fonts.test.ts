import { existsSync } from 'node:fs';
import { readFile } from 'node:fs/promises';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

import { describe, expect, it } from 'vitest';

import {
  WEB_FONTS,
  WEB_FONTS_MODULE,
  WEB_FONTS_PREFIX,
  WEB_FONT_WEIGHT,
  hashedName,
  webFontAssets,
  webFontFaces,
  webFontFiles,
  webFontLicenses,
  webFontUrlPrefix,
  webFontsCss,
  webFonts,
} from '../web-fonts';

type CssHooks = {
  resolveId: (id: string) => string | undefined;
  load: (id: string) => Promise<string | undefined>;
  configResolved: (config: unknown) => void;
};

function cssHooks(base = '/'): CssHooks {
  const [css] = webFonts();
  const hooks = css as unknown as CssHooks;
  const noop = () => {};
  hooks.configResolved({
    base,
    build: { assetsDir: 'assets' },
    logger: { warn: noop, warnOnce: noop },
  });
  return hooks;
}

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '../..');
const read = (file: string) => readFile(path.join(root, file), 'utf8');

describe('本文の字（web-fonts）', () => {
  it('字の名に中身の hash を入れ、中身が変われば名も変わる（版を上げても cache に古い字が残らない）', () => {
    const name = 'noto-sans-jp-japanese-wght-normal-1.woff2';
    const a = hashedName(name, new Uint8Array([1, 2, 3]));
    const b = hashedName(name, new Uint8Array([1, 2, 4]));
    expect(a).toMatch(/^noto-sans-jp-japanese-wght-normal-1\.[\w-]{10}\.woff2$/);
    expect(b).not.toBe(a);
    expect(hashedName(name, new Uint8Array([1, 2, 3]))).toBe(a);
  });

  it('CSS の url と配る名が揃い、どの名も package の中の実体の中身の hash を持つ', async () => {
    const files = await webFontFiles();
    const urls = [...(await webFontsCss()).matchAll(/url\('([^']+)'\)/g)].map(([, url]) => url!);
    expect(urls.length).toBe(files.size);
    for (const url of urls) {
      expect(url.startsWith(WEB_FONTS_PREFIX)).toBe(true);
      const name = url.slice(WEB_FONTS_PREFIX.length);
      const file = files.get(name);
      expect(file, url).toBeDefined();
      expect(hashedName(path.basename(file!), await readFile(file!))).toBe(name);
    }
  });

  it('三つの字を tailwind.css の --font-sans と同じ名で、400〜700 の太さで持つ', async () => {
    const faces = await webFontFaces();
    expect([...new Set(faces.map((face) => face.family))]).toEqual(
      WEB_FONTS.map((font) => font.family),
    );
    const css = await webFontsCss();
    expect(css).not.toMatch(/Variable'/);
    expect(css).not.toMatch(/https?:\/\//);
    const weights = css.match(/font-weight: ([^;]+);/g)!;
    expect(weights.length).toBe(faces.length);
    expect(weights.every((line) => line === `font-weight: ${WEB_FONT_WEIGHT};`)).toBe(true);
  });

  it('@font-face は build の時に組み、git に生成物を置かない（版を上げても組み直しの手が要らない）', async () => {
    expect(existsSync(path.join(root, 'src/assets/css/web-fonts.css'))).toBe(false);
    const tailwind = await read('src/assets/css/tailwind.css');
    expect(tailwind).not.toMatch(/web-fonts|fonts\.googleapis\.com|fonts\.gstatic\.com/);
    // 本番の頁と storybook の両方が virtual module を読む
    expect(await read('src/pages/+Head.vue')).toContain(`import '${WEB_FONTS_MODULE}';`);
    expect(await read('.storybook/preview.ts')).toContain(`import '${WEB_FONTS_MODULE}';`);
  });

  it('virtual module が @font-face を返す', async () => {
    const { resolveId, load } = cssHooks();
    const id = resolveId(WEB_FONTS_MODULE)!;
    expect(id).toBeDefined();
    expect(await load(id)).toBe(await webFontsCss());
    expect(resolveId('other.css')).toBeUndefined();
    expect(await load('other.css')).toBeUndefined();
  });

  it.each(['?direct', '?import', '?t=1767225600000', '?used', '?direct&t=1'])(
    'query の付いた id（%s）も受ける（vike dev は head に ?direct 付きで並べる）',
    async (query) => {
      const { resolveId, load } = cssHooks();
      const id = resolveId(`${WEB_FONTS_MODULE}${query}`);
      expect(id).toBe(`\0${WEB_FONTS_MODULE}${query}`);
      expect(await load(id!)).toBe(await webFontsCss());
      // dev の head の URL（/@id/__x00__virtual:web-fonts.css?direct）から Vite が組む id
      expect(await load(`\0${WEB_FONTS_MODULE}${query}`)).toBe(await webFontsCss());
    },
  );

  it('各 package の LICENSE を、中身を変えずに字と一緒に配る（OFL 1.1 の第 2 条）', async () => {
    const licenses = webFontLicenses();
    expect([...licenses.keys()]).toEqual(WEB_FONTS.map((font) => `licenses/${font.slug}/LICENSE`));
    for (const [name, file] of licenses) {
      const text = await readFile(file, 'utf8');
      expect(text, name).toContain('SIL Open Font License, Version 1.1');
      expect(text, name).toMatch(/^Copyright /);
    }
    const [, serve] = webFonts();
    const emitted: string[] = [];
    const generateBundle = serve!.generateBundle as unknown as (this: unknown) => Promise<void>;
    await generateBundle.call({
      emitFile: ({ fileName }: { fileName: string }) => emitted.push(fileName),
    });
    const assets = await webFontAssets();
    expect(emitted.sort()).toEqual([...assets.keys()].map((name) => `fonts/web/${name}`).sort());
    for (const name of licenses.keys()) expect(emitted).toContain(`fonts/web/${name}`);
  });

  it('README の Bundled third-party assets に三つの字とライセンスを書く', async () => {
    const readme = await read('README.md');
    const section = readme.slice(readme.indexOf('## Bundled third-party assets'));
    for (const font of WEB_FONTS) expect(section).toContain(font.family);
    expect(section).toContain('SIL Open Font License 1.1');
    expect(section).toContain('/fonts/web/licenses/');
  });

  it('base が相対（storybook の build）なら、字を CSS の file の位置からの相対の道で指す', async () => {
    expect(webFontUrlPrefix('/', 'assets')).toBe(WEB_FONTS_PREFIX);
    expect(webFontUrlPrefix('https://cdn.example.invalid/', 'assets')).toBe(WEB_FONTS_PREFIX);
    expect(webFontUrlPrefix('./', 'assets')).toBe('../fonts/web/');
    expect(webFontUrlPrefix('', 'assets')).toBe('../fonts/web/');
    expect(webFontUrlPrefix('./', 'static/assets')).toBe('../../fonts/web/');

    const { resolveId, load } = cssHooks('./');
    const css = (await load(resolveId(WEB_FONTS_MODULE)!))!;
    const urls = [...css.matchAll(/url\('([^']+)'\)/g)].map(([, url]) => url!);
    expect(urls.length).toBe((await webFontFiles()).size);
    expect(urls.every((url) => url.startsWith('../fonts/web/'))).toBe(true);
    // 本番の build（base が '/'）は絶対の道のまま
    const production = (await cssHooks('/').load(resolveId(WEB_FONTS_MODULE)!))!;
    expect(production).toBe(await webFontsCss());
    expect(production).not.toContain('../fonts/web/');
  });
});
