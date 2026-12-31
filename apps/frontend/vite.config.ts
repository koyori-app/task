/// <reference types="vitest/config" />
import dotenv from 'dotenv';
import vue from '@vitejs/plugin-vue';
import tailwindcss from '@tailwindcss/vite';
import { sentryVitePlugin } from '@sentry/vite-plugin';
import { analyzer, unstableRolldownAdapter } from 'vite-bundle-analyzer';
import { visualizer } from 'rollup-plugin-visualizer';

import { devtools } from '@tanstack/devtools-vite';
import Inspect from 'vite-plugin-inspect';
import VueDevTools from 'vite-plugin-vue-devtools';
import vike from 'vike/plugin';
import { defineConfig } from 'vite-plus';
import type { Plugin } from 'vite';
import { promises as fs } from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { zstdCompressSync } from 'node:zlib';
import { storybookTest } from '@storybook/addon-vitest/vitest-plugin';
import { playwright } from '@vitest/browser-playwright';
import { buildEnv } from './buildSrc/env';
import { pdfViewerAssets } from './buildSrc/pdf-viewer';
import { webFonts } from './buildSrc/web-fonts';
import {
  inspectViewer,
  probeViewer,
  scrollViewer,
  stepViewer,
  watchViewer,
} from './buildSrc/pdf-viewer-test-commands';
const dirname =
  typeof __dirname !== 'undefined' ? __dirname : path.dirname(fileURLToPath(import.meta.url));

dotenv.config({ path: path.resolve(dirname, '.env'), quiet: true });

// 添付の PDF のプレビューを実ブラウザで撃つ project（pdf-browser）の対象。コンマ区切りで選ぶ。
// 例: PDF_PREVIEW_BROWSERS=chromium,firefox,webkit
const pdfPreviewBrowsers = (process.env.PDF_PREVIEW_BROWSERS ?? 'chromium')
  .split(',')
  .map((name) => name.trim())
  .filter((name): name is 'chromium' | 'firefox' | 'webkit' =>
    ['chromium', 'firefox', 'webkit'].includes(name),
  );

const coderAllowedHost = buildEnv.CODER_AGENT_URL
  ? `.${new URL(buildEnv.CODER_AGENT_URL).hostname}`
  : undefined;

const sentryPlugin =
  process.env.NODE_ENV?.includes('prod') || buildEnv.FORCE_ENABLE_IN_DEV
    ? sentryVitePlugin({
        sourcemaps: {
          disable: false,
        },
      })
    : undefined;

function getBundleVisualizerPlugins() {
  if (process.env.FRONTEND_BUNDLE_VISUALIZER !== 'true') return [];

  const projectRoot = path.resolve(dirname, '../..');
  const statsFilename = process.env.FRONTEND_BUNDLE_VISUALIZER_FILE ?? 'bundle-stats.json';
  const commonOptions = {
    title: 'Task frontend bundle visualizer',
    gzipSize: true,
    brotliSize: true,
    projectRoot,
  };

  type RawReport = {
    nodeParts: Record<string, { zstdLength?: number }>;
    nodeMetas: Record<string, { id: string; moduleParts: Record<string, string> }>;
    options: Record<string, boolean>;
  };

  const zstdPlugin: Plugin = {
    name: 'frontend-bundle-diagnostics-zstd',
    async generateBundle(_outputOptions, outputBundle) {
      const statsPath = path.resolve(dirname, statsFilename);
      let raw: string;
      try {
        raw = await fs.readFile(statsPath, 'utf8');
      } catch (error) {
        const code = (error as NodeJS.ErrnoException).code;
        if (code === 'ENOENT') {
          throw new Error(
            `frontend-bundle-diagnostics: missing ${statsFilename}; rollup-plugin-visualizer must emit stats.json before the zstd plugin runs`,
          );
        }
        throw error;
      }
      const report = JSON.parse(raw) as RawReport;
      const metasById = new Map(Object.values(report.nodeMetas).map((meta) => [meta.id, meta]));

      for (const [bundleId, bundle] of Object.entries(outputBundle)) {
        if (bundle.type !== 'chunk') continue;
        for (const [moduleId, module] of Object.entries(bundle.modules)) {
          const reportId = moduleId.startsWith(projectRoot)
            ? moduleId.slice(projectRoot.length)
            : moduleId.replace(projectRoot, '');
          const partId = metasById.get(reportId)?.moduleParts[bundleId];
          if (!partId) continue;
          report.nodeParts[partId].zstdLength = module.code
            ? zstdCompressSync(Buffer.from(module.code, 'utf8')).byteLength
            : 0;
        }
      }

      report.options.zstd = true;
      await fs.writeFile(statsPath, JSON.stringify(report));
    },
  };
  const plugins = [
    Object.assign(
      visualizer({
        ...commonOptions,
        filename: statsFilename,
        template: 'raw-data',
      }),
      { applyToEnvironment: (environment: { name: string }) => environment.name === 'client' },
    ),
    Object.assign(zstdPlugin, {
      applyToEnvironment: (environment: { name: string }) => environment.name === 'client',
    }),
  ];

  if (process.env.FRONTEND_BUNDLE_VISUALIZER_HTML_FILE) {
    plugins.push(
      Object.assign(
        visualizer({
          ...commonOptions,
          filename: process.env.FRONTEND_BUNDLE_VISUALIZER_HTML_FILE,
          template: 'treemap',
        }),
        { applyToEnvironment: (environment: { name: string }) => environment.name === 'client' },
      ),
    );
  }

  return plugins;
}

// More info at: https://storybook.js.org/docs/next/writing-tests/integrations/vitest-addon

// SSR の依存を dist/server に同梱すると、tr46 の require('punycode/')（npm の punycode を指す書き方）が
// バンドル後に node:punycode/ になり、bun が「そんな組み込みは無い」と落ちる。
// 組み込みの node:punycode で同じ API が使えるので、出力の文字列だけ直す。
function punycodeBuiltinPlugin() {
  return {
    name: 'punycode-builtin',
    renderChunk(code: string) {
      return code.includes('"node:punycode/"')
        ? code.replaceAll('"node:punycode/"', '"node:punycode"')
        : null;
    },
  };
}

export default defineConfig(({ command }) => ({
  // Standalone build UI (vite build). Embedded client uses +onCreateApp inject.
  plugins: [
    ...getBundleVisualizerPlugins(),
    ...(buildEnv.ANALYZE ? [unstableRolldownAdapter(analyzer())] : []),
    ...(buildEnv.VITE_DEVTOOLS ? [devtools()] : []),
    ...(buildEnv.VUE_DEVTOOLS ? [VueDevTools({ appendTo: /\/src\/pages\/\+Layout\.vue/ })] : []),
    ...(buildEnv.VITE_INSPECT ? [Inspect({ build: false })] : []),
    vike(),
    punycodeBuiltinPlugin(),
    ...(sentryPlugin ? [sentryPlugin] : []),
    tailwindcss(),
    vue(),
    // 添付の PDF の viewer（public/pdf-viewer/）が使う pdf.js の file を配る
    pdfViewerAssets(),
    // 本文の字を Google Fonts から読まずに /fonts/web/ の下で配る（TASK-950）
    webFonts(),
  ],
  resolve: {
    alias: {
      '@/sentry.browser.config': path.resolve(dirname, 'sentry.browser.config.ts'),
      '#': path.resolve(dirname, 'server'),
      '@': path.resolve(dirname, 'src'),
    },
  },
  optimizeDeps: {
    include: ['vue', '@lucide/vue', '@phosphor-icons/vue'],
  },
  server: {
    proxy: {
      '/api': {
        target: buildEnv.API_BASE ?? 'http://localhost:3400',
        changeOrigin: true,
        rewrite: (path) => path.replace(/^\/api/, ''),
      },
      // MCP の OAuth のメタデータ。backend の同じパスへそのまま運ぶ
      '/.well-known/oauth-protected-resource': {
        target: buildEnv.API_BASE ?? 'http://localhost:3400',
        changeOrigin: true,
      },
      '/.well-known/oauth-authorization-server': {
        target: buildEnv.API_BASE ?? 'http://localhost:3400',
        changeOrigin: true,
      },
    },
    warmup: {
      clientFiles: [
        './src/pages/+Layout.vue',
        // './src/pages/index/+Page.vue'
      ],
    },
    allowedHosts: ['localhost', '127.0.0.1', ...(coderAllowedHost ? [coderAllowedHost] : [])],
  },
  ssr: {
    // SSR の依存を dist/server に同梱し、配布イメージに node_modules を積まずに済ませる
    // （apps/frontend/Dockerfile）。dev の module runner は CommonJS の依存をそのまま実行できず
    // SSR が落ちるので、全部の同梱は build だけにし、dev は以前から同梱していた @zxcvbn-ts に留める
    noExternal:
      command === 'build'
        ? true
        : ['@zxcvbn-ts/core', '@zxcvbn-ts/language-common', '@zxcvbn-ts/language-ja'],
    // jsdom は __dirname 相対で default-stylesheet.css 等を読むので同梱できない。
    // isomorphic-dompurify ごと外部に残し、Dockerfile がその閉包だけを node_modules に置く。
    // starry-night は実行時に vscode-oniguruma の onig.wasm を node_modules から読むので、同じく外部に残す
    external: ['isomorphic-dompurify', '@wooorm/starry-night'],
  },
  build: {
    // 本番は false にせず未設定にする。false だと sentryVitePlugin がソースマップを作らず、
    // 未設定なら送信できるときだけ hidden で作り、送った後に dist から消す
    sourcemap: buildEnv.ANALYZE || process.env.NODE_ENV !== 'production' || undefined,
  },
  test: {
    maxWorkers: 4,
    coverage: {
      provider: 'v8',
      reporter: ['lcov', 'text', 'json-summary', 'json'],
      reportsDirectory: './coverage',
      reportOnFailure: true,
      exclude: [
        '**/*.stories.{ts,tsx,js,jsx}',
        '**/*.story.{ts,tsx,js,jsx}',
        '**/.storybook/**',
        'storybook-static/**',
        'src/generated/**',
      ],
    },
    projects: [
      {
        // vitest 5 から inline の project は root の設定を受け継ぐ（extends の既定が true になった）。
        // unit は happy-dom で組むため、root の vike や tailwind の plugin を持ち込まず、これまでどおり
        // 自前の plugin と alias だけで組む
        extends: false,
        plugins: [vue()],
        resolve: {
          alias: {
            '@/sentry.browser.config': path.resolve(dirname, 'sentry.browser.config.ts'),
            '#': path.resolve(dirname, 'server'),
            '@': path.resolve(dirname, 'src'),
          },
        },
        test: {
          name: 'unit',
          environment: 'happy-dom',
          // 一つの試験の時間切れの上限を 15 秒にする（vitest の既定は 5 秒）。unit の project にだけ効く。
          // 何のために: pre-push の hook は frontend の全単体試験を並べて撃つ。Coder の load average が 10〜18 の中では、
          // 単独なら 1〜4 秒で通る試験が 5 秒を越えて次々に落ちた（#1209 とその後の実測: 5987ms、5118ms、6746ms）。
          // 一本ずつ上限を足して追うのをやめ、unit の既定を上げる。#1209 で個別に 30 秒にした二本はそのまま残す。
          // storybook の上限は、下の storybook の project で別に決める。e2e の上限は変えない。
          // 何が起きたら戻すか: 全単体試験を並べて撃っても、どの試験も 5 秒を十分下回るようになったら、既定に戻す。
          testTimeout: 15_000,
          // 偽の fetch に登録していない通信を試験の失敗にする（TASK-690）
          setupFiles: ['./src/test-setup/unregistered-fetch.ts'],
          include: [
            'src/**/*.{test,spec}.{ts,tsx}',
            'server/**/*.{test,spec}.{ts,tsx}',
            'buildSrc/**/*.{test,spec}.ts',
            'oxlint-plugins/**/*.{test,spec}.mjs',
            '../../.github/scripts/**/*.{test,spec}.mts',
          ],
          globals: true,
        },
      },
      {
        // 実ブラウザで、添付の PDF が描かれることと、PDF を名乗る別の物が文書として開かれぬことを検める。
        // unit と同じく、root の vike や tailwind の plugin は持ち込まず、自前の plugin と alias だけで組む
        extends: false,
        plugins: [vue(), pdfViewerAssets()],
        resolve: {
          alias: {
            '@/sentry.browser.config': path.resolve(dirname, 'sentry.browser.config.ts'),
            '#': path.resolve(dirname, 'server'),
            '@': path.resolve(dirname, 'src'),
          },
        },
        test: {
          name: 'pdf-browser',
          include: ['src/**/*.browser.ts'],
          browser: {
            enabled: true,
            headless: true,
            provider: playwright({}),
            // viewer の frame の中から、外へ届く道を試す（届かぬ事を縛る）。canvas を数え、中を送る
            commands: { probeViewer, inspectViewer, scrollViewer, watchViewer, stepViewer },
            instances: pdfPreviewBrowsers.map((browser) => ({ browser })),
          },
        },
      },
      {
        extends: true,
        plugins: [
          // The plugin will run tests for the stories defined in your Storybook config
          // See options at: https://storybook.js.org/docs/next/writing-tests/integrations/vitest-addon#storybooktest
          storybookTest({
            configDir: path.join(dirname, '.storybook'),
          }),
        ],
        test: {
          name: 'storybook',
          // 一つの試験の上限を 60 秒（既定は 15 秒）、iframe の準備とブラウザーの接続の上限を 180 秒（既定は 60 秒）にする。
          // 何のために: pre-commit の hook は、同じマシンで Rust のビルドが並ぶ中でもストーリーの試験を回す。そこで試験や
          // iframe の準備が時間切れになった（TASK-892）。20 コアでの実測では、全件が負荷なしで 37 秒、負荷 80 で 145 秒かかり、
          // 負荷 240 では 15 秒の時間切れが出た。
          // 何が起きたら戻すか: 負荷の高い中で回しても、どの試験も 15 秒を十分下回るようになったら、既定に戻す。
          testTimeout: 60_000,
          env: { VITEST_BROWSER_IFRAME_TIMEOUT: '180000' },
          browser: {
            enabled: true,
            headless: true,
            connectTimeout: 180_000,
            provider: playwright({}),
            instances: [
              {
                browser: 'chromium',
              },
            ],
          },
        },
      },
    ],
  },
  fmt: {
    singleQuote: true,
    trailingComma: 'all',
    ignorePatterns: [
      'content/**/*.md',
      // renderDescription の事前生成 fixture (toMatchFileSnapshot)。整形すると
      // レンダラ出力とのバイト一致が壊れ drift 検査が偽陽性で落ちる
      'src/lib/kfm-story-fixtures/rendered/**',
      // 本文の字の @font-face（pnpm run fonts:web が package の CSS から組む）。整形すると
      // buildSrc/__tests__/web-fonts.test.ts の突き合わせが偽陽性で落ちる
      'src/assets/css/web-fonts.css',
    ],
  },
  lint: {
    plugins: ['oxc', 'typescript', 'unicorn', 'vue'],
    jsPlugins: [
      '@koyori-app/oxlint-plugin-api-path-params',
      path.resolve(dirname, 'oxlint-plugins/no-date-now.mjs'),
    ],
    rules: {
      'api-path-params/no-raw-route-id-in-api-path': 'error',
    },
    overrides: [
      {
        files: ['src/**/*.{ts,tsx,vue}'],
        rules: {
          'no-date-now/no-date-now': 'error',
        },
      },
    ],
    options: { typeAware: true, typeCheck: true },
  },
}));
