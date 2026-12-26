import os from 'node:os';
import path from 'node:path';

const FRONTEND = path.resolve('apps/frontend');

export default {
  // 整形のあと、変えたファイルに関係する単体テストだけを回す（全件は pre-push で回す）。
  // lint-staged はコマンドをシェルを通さずに分けるので、bash -c と引用符の入れ子は使わない
  // （入れ子にするとパスが届かず、--passWithNoTests で何も回らずに通る）
  // ストーリーの play 関数も、変えたファイルに関係するものを回す。CI でこれを回すのは VRT の撮影だけで、
  // そこで 1 件でも落ちると VRT のビルド全体が failed になる（部品の role を変えてストーリーが古い role を
  // 探し続けた例がある）。共通の decorator を通じてほぼ全部のストーリーが関係に入るので、30 秒ほどかかる
  "apps/frontend/**/*.{ts,tsx,vue,js,jsx,mjs,cjs}": (files) => {
    const relative = files.map((file) => path.relative(FRONTEND, file)).join(" ");
    // マシンの負荷が高いときだけ、ストーリーの試験を 4 並列から 2 並列に下げる。Rust のビルドが並ぶ負荷の下で、
    // 4 並列では「モジュールを読み込めない」などで落ち、2 並列では通ったという報告による（TASK-892）。
    // 空ループで作った負荷では再現せず、効果は確かめられていない。1 分平均の負荷は実際の負荷より遅れて動く。
    // 環境変数 VITEST_MAX_WORKERS を渡せば、そちらが勝つ
    const busy = os.loadavg()[0] >= os.availableParallelism();
    const storybookWorkers = busy ? " --maxWorkers=2" : "";
    return [
      "bash -c \"cd apps/frontend && pnpm fmt\"",
      `pnpm --dir apps/frontend exec vp test related --project unit --run --passWithNoTests ${relative}`,
      `pnpm --dir apps/frontend exec vp test related --project storybook --run --passWithNoTests${storybookWorkers} ${relative}`,
    ];
  },
  "apps/backend/**/*.rs": () => [
    "bash -c \"cd apps/backend && cargo fmt --all\"",
    "bash -c \"cd apps/backend && cargo clippy --workspace --all-targets -- -D warnings\"",
  ],
};
