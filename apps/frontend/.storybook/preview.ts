import type { Preview } from '@storybook/vue3-vite';
import { assertNoUnregisteredFetch, resetUnregisteredFetch } from './unregistered-fetch';
import { configure } from 'storybook/test';
// 字の注釈（著作権表示とライセンス）を CSS の file の頭に置くため、tailwind.css より先に読む（buildSrc/web-fonts.ts）
import 'virtual:web-fonts-notice.css';
import '@/assets/css/tailwind.css';
// 本文の字の @font-face（buildSrc/web-fonts.ts が組む。本番の +Head.vue と同じ）
import 'virtual:web-fonts.css';
import { setRenderTransport } from '@/composables/useRenderedComment';

// コメント・指摘の本文は本番ではサーバの口（/internal/render-description）で描く。Storybook には
// その口が無いので、同じ描画（render-batch）をブラウザで呼ぶ。fetch のモックを替える story があっても
// 描画は fetch を通らないので影響を受けない
setRenderTransport(async (items) =>
  (await import('../server/middlewares/render-batch')).renderBatch(items),
);

// VRT 全体の並列描画や、同じマシンで並ぶ Rust のビルドの負荷に備え、全 story の findBy* / waitFor に適用する。
// 既定の 1 秒では、個々の story が正常でも応答が間に合わないことがある。5 秒でも、負荷 240 の下で
// TaskTable.stories.ts の 2 件が時間切れになった（TASK-892）。条件が揃えばすぐ進むので、通る story の時間も
// VRT の撮影の時間も延びない。長くなるのは落ちる story だけで、VRT の 1 story の上限（30 秒）より短くしてある。
configure({ asyncUtilTimeout: 15_000 });

// Date.now は意図的に凍結していない(経過時間は performance.now を使う)
const MOCKED_NOW = '2026-07-15T12:00:00+09:00';

const preview: Preview = {
  beforeEach: () => {
    resetUnregisteredFetch();
    const SystemDate = globalThis.Date;
    const fixedTimestamp = SystemDate.parse(MOCKED_NOW);
    const FrozenDate = new Proxy(SystemDate, {
      apply: (Target) => new Target(fixedTimestamp).toString(),
      construct: (Target, args, NewTarget) =>
        Reflect.construct(Target, args.length === 0 ? [fixedTimestamp] : args, NewTarget),
    });

    globalThis.Date = FrozenDate;

    return () => {
      globalThis.Date = SystemDate;
    };
  },
  // 偽の応答に登録していない backend への通信があった物語を落とす（unregistered-fetch.ts）
  afterEach: () => {
    assertNoUnregisteredFetch();
  },
  parameters: {
    controls: {
      matchers: {
        color: /(background|color)$/i,
        date: /Date$/i,
      },
    },

    a11y: {
      // 'todo' - show a11y violations in the test UI only
      // 'error' - fail CI on a11y violations
      // 'off' - skip a11y checks entirely
      test: 'todo',
    },
  },
};

export default preview;
