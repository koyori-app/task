// 本文の字の @font-face（src/assets/css/web-fonts.css）を、@fontsource-variable の package の CSS から組み直す。
//
// 使い方（apps/frontend で）:
//   pnpm run fonts:web
//
// 字の package（@fontsource-variable/google-sans-flex・noto-sans-jp・noto-sans）の版を上げた時に撃つ。
// 版が変わると file の名や unicode-range の小分けが変わりうる。書き直さずにいると
// buildSrc/__tests__/web-fonts.test.ts が落ちる。組み方は buildSrc/web-fonts.ts に書いてある。
// 字の file そのものは写さない（dev は package から直に配り、build は dist/client/fonts/web/ へ写す）。
import { writeFile } from 'node:fs/promises';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

import { WEB_FONTS_CSS, webFontsCss } from '../../buildSrc/web-fonts.ts';

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '../..');
await writeFile(path.join(root, WEB_FONTS_CSS), await webFontsCss());
console.log(`wrote ${WEB_FONTS_CSS}`);
