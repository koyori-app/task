import type { StorybookConfig } from '@storybook/vue3-vite';
import { realpathSync } from 'node:fs';
import { createRequire } from 'node:module';
import path from 'node:path';
import { mergeConfig } from 'vite';

// KFM の描画（starry-night）がブラウザで読む onig.wasm。既定では https://esm.sh から取るので、
// 同じ依存の写しを配って試験が外の網に頼らぬようにする（preview の unregistered-fetch.ts が回す）
const starryNight = realpathSync(new URL('../node_modules/@wooorm/starry-night', import.meta.url));
const onigWasmDir = path.dirname(
  createRequire(path.join(starryNight, 'package.json')).resolve(
    'vscode-oniguruma/release/onig.wasm',
  ),
);

const config: StorybookConfig = {
  stories: ['../stories/**/*.mdx', '../stories/**/*.stories.@(js|jsx|mjs|ts|tsx)'],
  addons: [
    '@chromatic-com/storybook',
    '@storybook/addon-vitest',
    '@storybook/addon-a11y',
    '@storybook/addon-docs',
  ],
  framework: '@storybook/vue3-vite',
  // Storybook には backend が無いので、外部リンクの favicon (/api/v1/favicons/{host}) の
  // 固定の画像だけをここから配る (KFM の story が favicon の描画を撮れるようにする。製品コードは分岐しない)
  staticDirs: ['./static', { from: onigWasmDir, to: '/vendor/vscode-oniguruma' }],
  viteFinal: async (config) =>
    mergeConfig(config, {
      resolve: {
        alias: {
          'vike/client/router': new URL('./mocks/vike-client-router.ts', import.meta.url).pathname,
        },
      },
    }),
};
export default config;
