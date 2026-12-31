import { readFile } from 'node:fs/promises';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

import { describe, expect, it } from 'vitest';

import {
  WEB_FONTS,
  WEB_FONTS_CSS,
  WEB_FONTS_PREFIX,
  WEB_FONT_WEIGHT,
  webFontFaces,
  webFontFiles,
  webFontsCss,
} from '../web-fonts';

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '../..');
const committedCss = () => readFile(path.join(root, WEB_FONTS_CSS), 'utf8');

describe('本文の字（web-fonts）', () => {
  it('書き出した @font-face が package の CSS と食い違わない（版を上げたら pnpm run fonts:web）', async () => {
    expect(await committedCss()).toBe(await webFontsCss());
  });

  it('三つの字を tailwind.css の --font-sans と同じ名で、400〜700 の太さで持つ', async () => {
    const faces = await webFontFaces();
    expect([...new Set(faces.map((face) => face.family))]).toEqual(
      WEB_FONTS.map((font) => font.family),
    );
    const css = await committedCss();
    expect(css).not.toMatch(/Variable'/);
    expect(
      css.match(/font-weight: ([^;]+);/g)!.every((line) => line.includes(WEB_FONT_WEIGHT)),
    ).toBe(true);
  });

  it('字の file は絶対の道で指し、どれも package の中に在る（Vite の asset にしない）', async () => {
    const files = await webFontFiles();
    const urls = [...(await committedCss()).matchAll(/url\('([^']+)'\)/g)].map(([, url]) => url!);
    expect(urls.length).toBe(files.size);
    for (const url of urls) {
      expect(url.startsWith(WEB_FONTS_PREFIX)).toBe(true);
      const file = files.get(url.slice(WEB_FONTS_PREFIX.length));
      expect(file, url).toBeDefined();
      await expect(readFile(file!)).resolves.toBeInstanceOf(Buffer);
    }
  });

  it('外の字の配り手を指さない', async () => {
    expect(await committedCss()).not.toMatch(/https?:\/\//);
  });
});
