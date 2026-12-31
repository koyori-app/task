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
  webFontFaces,
  webFontFiles,
  webFontsCss,
  webFonts,
} from '../web-fonts';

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
    const [css] = webFonts();
    const resolve = css!.resolveId as (id: string) => string | undefined;
    const load = css!.load as (id: string) => Promise<string | undefined>;
    const id = resolve(WEB_FONTS_MODULE)!;
    expect(id).toBeDefined();
    expect(await load(id)).toBe(await webFontsCss());
    expect(resolve('other.css')).toBeUndefined();
  });
});
